// SPDX-License-Identifier: MIT OR Apache-2.0

//! [`FilePlanSource`]: plans that are lists of local files.
//!
//! A plan exists once [`FilePlans::register`] has recorded its paths, and only those paths are
//! ever read. The first file is the plan's index and the rest are its notes. Their content is read
//! from disk on every request, so an edit shows up on the next load.

use super::{ItemContent, PlanItemKind, PlanSourceError, PlanUrl};
use crate::{
    policy,
    reviews::bucket::{files::FileStore, KvBucket, UpdateError},
};
use chrono::TimeDelta;
use disk::{blocking, Access, Denied, PlanFile};
use harnx_core::cid_url::CidUrl;
use record::{json, record_key, renew_after, Record, Stored};
use sha2::{Digest as _, Sha256};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
};

mod disk;
mod record;
mod roots;
mod source;

pub use roots::PlanRoots;
pub use source::FilePlanSource;

/// The agent segment of every file plan's URL.
const AGENT: &str = "files";
pub(crate) const MAX_PATHS: usize = 64;
/// Hex characters of the path list's hash that make up the URL's session segment.
const SESSION_CHARS: usize = 32;
/// The largest record of a file plan's paths, which the plans bucket is opened with.
const PLAN_RECORD_BYTES: usize = 64 * 1024;

/// Which local files make up each file plan. A plan exists once its path list is registered.
pub struct FilePlans {
    bucket: Arc<dyn KvBucket>,
    max_file_bytes: usize,
    /// The most content one load may return, which is what an HTTP response can carry.
    response_bytes: usize,
    /// How old a record gets before viewing its plan renews it.
    renew_after: TimeDelta,
}

impl FilePlans {
    /// The plans registered in `store`'s `plans` bucket.
    pub fn open(store: &FileStore, max_file_bytes: usize) -> anyhow::Result<Self> {
        let bucket = store.bucket("plans", PLAN_RECORD_BYTES)?;
        Ok(Self::new(bucket, max_file_bytes, store.retention()))
    }

    /// `retention` is how long `bucket` keeps a record.
    pub fn new(bucket: Arc<dyn KvBucket>, max_file_bytes: usize, retention: TimeDelta) -> Self {
        Self {
            bucket,
            max_file_bytes,
            response_bytes: policy::HTTP_RESPONSE_BYTES,
            renew_after: renew_after(retention),
        }
    }

    /// Records `paths` (the first is the index, the rest are notes, in order) and returns the
    /// plan's URL. Relative paths are resolved against `cwd`. Registering the same canonical
    /// list again returns the same URL and renews the record. Every file is read first, so that
    /// one the plan couldn't show is refused here, by name. Reading stops once the files are more
    /// than a load may return. A file outside `roots` is refused before anything of it is read.
    pub async fn register(
        &self,
        cwd: &Path,
        paths: &[PathBuf],
        roots: &PlanRoots,
    ) -> Result<PlanUrl, PlanSourceError> {
        if !(1..=MAX_PATHS).contains(&paths.len()) {
            return Err(PlanSourceError::InvalidPaths(
                "give 1 to 64 plan file paths",
            ));
        }
        let mut canonical = Vec::with_capacity(paths.len());
        let mut size = 0;
        for path in paths {
            if path.as_os_str().is_empty() {
                // It would resolve to `cwd`.
                return Err(PlanSourceError::InvalidFile {
                    path: String::new(),
                    reason: "the path is empty".into(),
                });
            }
            let resolved = resolve(roots, cwd, path).await?;
            if canonical.contains(&resolved) {
                return Err(PlanSourceError::InvalidPaths("a plan file is listed twice"));
            }
            size += self.check_file(path, &resolved, roots).await?;
            if size > self.response_bytes {
                return Err(PlanSourceError::FilesTooLarge {
                    size: size as u64,
                    max: self.response_bytes as u64,
                });
            }
            canonical.push(resolved);
        }
        let session = session_of(&canonical)?;
        let slug = slug(&canonical[0], "plan");
        let plan = PlanUrl::parse(&format!("cid:plan:{AGENT}/{session}/{slug}"))?;
        let value = json(&Record::new(slug, canonical))?;
        // The bucket would refuse it too, but only as unavailable.
        if value.len() > PLAN_RECORD_BYTES {
            return Err(PlanSourceError::InvalidPaths(
                "the plan file paths are too long",
            ));
        }
        self.bucket
            .put(&record_key(&session), value.into())
            .await
            .map_err(|_| PlanSourceError::Unavailable)?;
        Ok(plan)
    }

    /// Reads the file at `resolved` as a plan load would, and returns the size of its text as JSON,
    /// which is how the page gets it. Errors name it as `given`.
    async fn check_file(
        &self,
        given: &Path,
        resolved: &str,
        roots: &PlanRoots,
    ) -> Result<usize, PlanSourceError> {
        let access = Access {
            root: roots.holding(Path::new(resolved)).map(Path::to_owned),
            denied: Denied::Unreadable,
        };
        let file = PlanFile {
            url: given.display().to_string(),
            kind: PlanItemKind::Note,
            path: resolved.into(),
        };
        match self.read(file, access).await {
            Ok(item) => Ok(json(&item.content)?.len()),
            Err(error) => Err(refused(given, error)),
        }
    }

    /// Rewrites the record of the plan that `url` names an item of, when it was last written long
    /// enough ago, so a plan that is still being reviewed outlives retention. Failures are logged,
    /// never returned.
    pub async fn renew(&self, url: &CidUrl) {
        match self.try_renew(url).await {
            Ok(()) | Err(PlanSourceError::NotFound(_)) => (),
            Err(error) => eprintln!("harnx-review could not renew the plan of {url}: {error}"),
        }
    }

    async fn try_renew(&self, url: &CidUrl) -> Result<(), PlanSourceError> {
        let stored = self.stored(url).await?;
        let record = stored.record;
        if !record.renewal_due(self.renew_after) {
            return Ok(());
        }
        let value = json(&Record::new(record.slug, record.paths))?.into();
        match self
            .bucket
            .update(&stored.key, value, stored.revision, None)
            .await
        {
            // On a conflict, whoever wrote the record since has renewed it.
            Ok(_) | Err(UpdateError::Conflict) => Ok(()),
            Err(_) => Err(PlanSourceError::Unavailable),
        }
    }

    /// The files of the plan that `url` names an item of, the index first.
    async fn files(&self, url: &CidUrl) -> Result<Vec<PlanFile>, PlanSourceError> {
        let stored = self.stored(url).await?;
        Ok(plan_files(&stored.plan_url, stored.record.paths))
    }

    /// The record of the plan that `url` names an item of.
    async fn stored(&self, url: &CidUrl) -> Result<Stored, PlanSourceError> {
        let not_found = || PlanSourceError::NotFound(url.to_string());
        let (session, slug) = file_plan(url).ok_or_else(not_found)?;
        let key = record_key(session);
        let entry = self
            .bucket
            .get(&key)
            .await
            .map_err(|_| PlanSourceError::Unavailable)?
            .ok_or_else(not_found)?;
        let value = entry.value.ok_or_else(not_found)?;
        let record = Record::decode(&value).map_err(PlanSourceError::Read)?;
        // The slug isn't part of the key; checking it keeps one plan at one URL.
        if record.slug != slug {
            return Err(not_found());
        }
        Ok(Stored {
            plan_url: format!("cid:plan:{AGENT}/{session}/{slug}"),
            key,
            revision: entry.revision,
            record,
        })
    }

    /// Refuses a load whose items so far come to `size` bytes, if that is already too many.
    fn check_response(&self, size: usize) -> Result<(), PlanSourceError> {
        if size <= self.response_bytes {
            return Ok(());
        }
        Err(PlanSourceError::TooLarge {
            size: size as u64,
            max: self.response_bytes as u64,
        })
    }

    async fn read(&self, file: PlanFile, access: Access) -> Result<ItemContent, PlanSourceError> {
        let max = self.max_file_bytes;
        blocking(move || file.read(max, access)).await
    }
}

/// [`PlanRoots::resolve`] off the async threads.
async fn resolve(roots: &PlanRoots, cwd: &Path, given: &Path) -> Result<String, PlanSourceError> {
    let (roots, cwd, given) = (roots.clone(), cwd.to_owned(), given.to_owned());
    blocking(move || roots.resolve(&cwd, &given)).await
}

/// The error for a file that can't be registered, which names it as `given`.
fn refused(given: &Path, error: PlanSourceError) -> PlanSourceError {
    let reason = match error {
        PlanSourceError::TooLarge { size, max } => {
            format!("{size} bytes, over the {max} byte limit")
        }
        PlanSourceError::Read(error) => error.root_cause().to_string(),
        // The path was resolved just before, so something is there.
        PlanSourceError::NotFound(_) => "not a regular file".to_owned(),
        other => return other,
    };
    PlanSourceError::InvalidFile {
        path: given.display().to_string(),
        reason,
    }
}

/// The session and slug segments of `url`, if it names an item of a file plan.
fn file_plan(url: &CidUrl) -> Option<(&str, &str)> {
    match url {
        CidUrl::Plan { session, slug, .. }
            if session.agent.as_deref() == Some(AGENT)
                && session.session_id.len() == SESSION_CHARS =>
        {
            Some((&session.session_id, slug))
        }
        _ => None,
    }
}

/// The plan's identity: the start of the hash of its canonical path list.
fn session_of(paths: &[String]) -> Result<String, PlanSourceError> {
    let digest = Sha256::digest(json(&paths)?);
    Ok(digest
        .iter()
        .take(SESSION_CHARS / 2)
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// The items `paths` make up, with their URLs.
fn plan_files(plan_url: &str, paths: Vec<String>) -> Vec<PlanFile> {
    let mut used = HashSet::new();
    paths
        .into_iter()
        .enumerate()
        .map(|(position, path)| {
            let (url, kind) = if position == 0 {
                (plan_url.to_owned(), PlanItemKind::Index)
            } else {
                let id = unique(&mut used, slug(&path, "note"));
                (format!("{plan_url}/notes/{id}"), PlanItemKind::Note)
            };
            PlanFile {
                url,
                kind,
                path: path.into(),
            }
        })
        .collect()
}

/// `id`, or the first of `id-2`, `id-3`, … that isn't in `used`; adds it.
fn unique(used: &mut HashSet<String>, id: String) -> String {
    let mut candidate = id.clone();
    let mut suffix = 2;
    while !used.insert(candidate.clone()) {
        candidate = format!("{id}-{suffix}");
        suffix += 1;
    }
    candidate
}

/// The file stem of `path` as a URL slug, or `fallback` when nothing of it is left.
fn slug(path: &str, fallback: &str) -> String {
    let stem = Path::new(path).file_stem().unwrap_or_default();
    let slug = stem
        .to_string_lossy()
        .to_lowercase()
        .split(|c: char| !matches!(c, 'a'..='z' | '0'..='9'))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if slug.is_empty() {
        fallback.to_owned()
    } else {
        slug
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan_source::PlanSource;
    use chrono::{DateTime, Utc};
    use serde_json::{json, Value};
    use std::fs;

    const MAX: usize = 64;

    struct Fixture {
        dir: tempfile::TempDir,
        plans: Arc<FilePlans>,
        source: FilePlanSource,
        bucket: Arc<dyn KvBucket>,
        /// The fixture's directory.
        roots: PlanRoots,
    }

    impl Fixture {
        /// An index and one note, written but not registered.
        fn new() -> Self {
            Self::with(policy::HTTP_RESPONSE_BYTES, TimeDelta::days(30))
        }

        fn with_response_limit(response_bytes: usize) -> Self {
            Self::with(response_bytes, TimeDelta::days(30))
        }

        fn with(response_bytes: usize, retention: TimeDelta) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let store = FileStore::open(&dir.path().join("store"), retention.to_std().unwrap());
            let store = store.unwrap();
            let bucket: Arc<dyn KvBucket> = store.bucket("plans", PLAN_RECORD_BYTES).unwrap();
            let plans = Arc::new(FilePlans {
                response_bytes,
                ..FilePlans::new(bucket.clone(), MAX, store.retention())
            });
            let roots = PlanRoots::open(dir.path(), &[]).unwrap();
            let source = FilePlanSource::within(plans.clone(), roots.clone());
            let fx = Self {
                roots,
                dir,
                plans,
                source,
                bucket,
            };
            fx.write("Design Doc.md", "intro\n# The design \nmore\n");
            fx.write("notes/Open_Questions.md", "Why?\n");
            fx
        }

        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        /// `name` in the fixture's canonical directory, with no other link resolved.
        #[cfg(unix)]
        fn roots_path(&self, name: &str) -> String {
            let dir = self.dir.path().canonicalize().unwrap();
            dir.join(name).to_str().unwrap().to_owned()
        }

        fn write(&self, name: &str, content: impl AsRef<[u8]>) {
            let path = self.path(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }

        async fn try_register(&self, names: &[&str]) -> Result<PlanUrl, PlanSourceError> {
            let paths: Vec<_> = names.iter().map(PathBuf::from).collect();
            let cwd = self.dir.path();
            self.plans.register(cwd, &paths, &self.roots).await
        }

        async fn register(&self) -> PlanUrl {
            self.try_register(&["Design Doc.md", "notes/Open_Questions.md"])
                .await
                .unwrap()
        }

        async fn item(&self, url: &str) -> Result<ItemContent, PlanSourceError> {
            self.source.item(&CidUrl::parse(url).unwrap()).await
        }

        /// The only plan's record: its key, revision and JSON.
        async fn record(&self) -> (String, u64, Value) {
            let keys = self.bucket.keys("").await.unwrap();
            let [key] = &keys[..] else {
                panic!("{keys:?}");
            };
            let entry = self.bucket.get(key).await.unwrap().unwrap();
            let record = serde_json::from_slice(&entry.value.unwrap()).unwrap();
            (key.clone(), entry.revision, record)
        }

        /// Rewrites the only plan's record with this `renewed_at`, or with none, and returns
        /// its new revision.
        async fn set_renewed_at(&self, renewed_at: Option<DateTime<Utc>>) -> u64 {
            let (key, _, mut record) = self.record().await;
            let fields = record.as_object_mut().unwrap();
            fields.remove("renewed_at");
            if let Some(at) = renewed_at {
                fields.insert("renewed_at".into(), json!(at));
            }
            let value = record.to_string().into();
            self.bucket.put(&key, value).await.unwrap()
        }

        /// Asserts that registering the design doc and `name` fails because of that file, and
        /// leaves nothing in the bucket. Returns the reason.
        async fn refused_file(&self, name: &str) -> String {
            let error = self
                .try_register(&["Design Doc.md", name])
                .await
                .unwrap_err();
            self.assert_nothing_stored().await;
            let PlanSourceError::InvalidFile { path, reason } = error else {
                panic!("{error}");
            };
            assert_eq!(path, name);
            reason
        }

        async fn assert_nothing_stored(&self) {
            assert_eq!(self.bucket.keys("").await.unwrap(), Vec::<String>::new());
        }
    }

    /// The URL of a plan that was never registered, with a session segment this long.
    fn unknown_plan(session_chars: usize) -> String {
        format!("cid:plan:files/{}/x", "0".repeat(session_chars))
    }

    /// The URL of the fixture's note.
    fn fixture_note(plan: &PlanUrl) -> String {
        format!("{plan}/notes/open-questions")
    }

    fn assert_not_found<T>(result: Result<T, PlanSourceError>, what: &str) {
        match result {
            Err(PlanSourceError::NotFound(missing)) => assert_eq!(missing, what),
            Err(error) => panic!("{what}: {error}"),
            Ok(_) => panic!("{what} was found"),
        }
    }

    #[tokio::test]
    async fn registering_returns_a_stable_canonical_url() {
        let fx = Fixture::new();
        let plan = fx.register().await;
        let text = plan.to_string();
        let session = text
            .strip_prefix("cid:plan:files/")
            .and_then(|rest| rest.strip_suffix("/design-doc"))
            .unwrap_or_else(|| panic!("{text}"));
        assert_eq!(session.len(), 32);
        assert!(session
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));

        assert_eq!(fx.register().await, plan);
        let absolute = [fx.path("Design Doc.md"), fx.path("notes/Open_Questions.md")];
        assert_eq!(
            fx.plans
                .register(Path::new("/"), &absolute, &fx.roots)
                .await
                .unwrap(),
            plan
        );
        let respelled = ["./Design Doc.md", "notes/./Open_Questions.md"];
        assert_eq!(fx.try_register(&respelled).await.unwrap(), plan);
        let reversed = ["notes/Open_Questions.md", "Design Doc.md"];
        assert_ne!(fx.try_register(&reversed).await.unwrap(), plan);
    }

    #[tokio::test]
    async fn items_are_the_index_then_notes_with_file_line_content() {
        let fx = Fixture::new();
        let plan = fx.register().await;
        let content = fx.source.load(&plan).await.unwrap();
        assert_eq!(content.plan_url, plan.to_string());
        assert!(content.attachments.is_empty());
        let [index, note] = &content.items[..] else {
            panic!("{:?}", content.items);
        };
        assert_eq!(index.kind, PlanItemKind::Index);
        assert_eq!(index.url, plan.to_string());
        assert_eq!(index.title, "The design");
        assert_eq!(index.content, "intro\n# The design \nmore\n");
        assert_eq!(note.kind, PlanItemKind::Note);
        assert_eq!(note.url, fixture_note(&plan));
        assert_eq!(note.title, "Open_Questions.md");
        assert_eq!(note.content, "Why?\n");
        for item in &content.items {
            assert_eq!(&fx.item(&item.url).await.unwrap(), item);
        }
    }

    #[tokio::test]
    async fn note_ids_are_unique_in_list_order() {
        let fx = Fixture::new();
        let names = ["a/Notes.md", "b/notes.md", "c/NOTES.md", "d/notes-2.md"];
        for name in names {
            fx.write(name, name);
        }
        let list = [&["Design Doc.md"], &names[..]].concat();
        let plan = fx.try_register(&list).await.unwrap();
        let items = fx.source.load(&plan).await.unwrap().items;
        let notes: Vec<_> = items[1..]
            .iter()
            .map(|item| (item.url.rsplit('/').next().unwrap(), item.content.as_str()))
            .collect();
        assert_eq!(
            notes,
            [
                ("notes", names[0]),
                ("notes-2", names[1]),
                ("notes-3", names[2]),
                ("notes-2-2", names[3]),
            ]
        );
    }

    #[test]
    fn slugs_keep_only_url_safe_characters() {
        for (path, expected) in [
            ("/x/Design  Doc (v2).md", "design-doc-v2"),
            ("/x/--Étude--.md", "tude"),
            ("/x/日本.md", "plan"),
        ] {
            assert_eq!(slug(path, "plan"), expected);
        }
    }

    #[tokio::test]
    async fn editing_a_file_changes_only_that_items_revision() {
        let fx = Fixture::new();
        let plan = fx.register().await;
        let before = fx.source.load(&plan).await.unwrap().items;
        fx.write("notes/Open_Questions.md", "Why not?\n");
        let after = fx.source.load(&plan).await.unwrap().items;
        assert_eq!(after[0], before[0]);
        assert_eq!(after[1].content, "Why not?\n");
        assert_ne!(after[1].revision, before[1].revision);
    }

    #[tokio::test]
    async fn a_missing_note_is_skipped_and_a_missing_index_fails() {
        let fx = Fixture::new();
        let plan = fx.register().await;
        let note = fixture_note(&plan);
        fs::remove_file(fx.path("notes/Open_Questions.md")).unwrap();
        let items = fx.source.load(&plan).await.unwrap().items;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, PlanItemKind::Index);
        assert_not_found(fx.item(&note).await, &note);
        // The same when the note's directory is gone too.
        fs::remove_dir(fx.path("notes")).unwrap();
        assert_not_found(fx.item(&note).await, &note);

        fs::remove_file(fx.path("Design Doc.md")).unwrap();
        assert_not_found(fx.source.load(&plan).await, &plan.to_string());
    }

    #[tokio::test]
    async fn bad_files_get_typed_errors() {
        let fx = Fixture::new();
        let plan = fx.register().await;
        let url = plan.to_string();
        fx.write("Design Doc.md", vec![b'x'; MAX]);
        assert_eq!(fx.item(&url).await.unwrap().content.len(), MAX);
        fx.write("Design Doc.md", vec![b'x'; MAX + 9]);
        let error = fx.item(&url).await.unwrap_err();
        let PlanSourceError::TooLarge { size, max } = error else {
            panic!("{error}");
        };
        assert_eq!((size, max), (MAX as u64 + 9, MAX as u64));

        fx.write("Design Doc.md", b"\xff\xfe");
        let error = fx.source.load(&plan).await.unwrap_err();
        assert!(matches!(error, PlanSourceError::Read(_)), "{error}");
        assert!(error.to_string().contains("not UTF-8"), "{error}");

        fs::remove_file(fx.path("Design Doc.md")).unwrap();
        fs::create_dir(fx.path("Design Doc.md")).unwrap();
        assert_not_found(fx.item(&url).await, &url);
    }

    /// The link's target was never registered.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_registered_file_replaced_by_a_link_is_not_followed() {
        let fx = Fixture::new();
        let url = fx.register().await.to_string();
        fx.write("other.md", "not registered");
        fs::remove_file(fx.path("Design Doc.md")).unwrap();
        std::os::unix::fs::symlink(fx.path("other.md"), fx.path("Design Doc.md")).unwrap();
        assert_not_found(fx.item(&url).await, &url);
    }

    /// As when servers in two projects share one store.
    #[tokio::test]
    async fn a_plan_is_served_only_within_the_sources_roots() {
        let fx = Fixture::new();
        let plan = fx.register().await;
        let (index, note) = (plan.to_string(), fixture_note(&plan));
        let elsewhere = tempfile::tempdir().unwrap();
        // The second holds only the note, and a plan isn't shown without its index.
        for root in [elsewhere.path(), &fx.path("notes")] {
            let roots = PlanRoots::open(root, &[]).unwrap();
            let other = FilePlanSource::within(fx.plans.clone(), roots);
            assert_not_found(other.load(&plan).await, &index);
            let item = other.item(&CidUrl::parse(&index).unwrap()).await;
            assert_not_found(item, &index);
        }
        let roots = PlanRoots::open(elsewhere.path(), &[]).unwrap();
        let other = FilePlanSource::within(fx.plans.clone(), roots);
        assert_not_found(other.item(&CidUrl::parse(&note).unwrap()).await, &note);

        assert_eq!(fx.source.load(&plan).await.unwrap().items.len(), 2);
        let unrestricted = FilePlanSource::unrestricted(fx.plans.clone());
        assert_eq!(unrestricted.load(&plan).await.unwrap().items.len(), 2);
    }

    /// As when an agent can write the store.
    #[tokio::test]
    async fn a_record_rewritten_to_an_outside_path_is_not_served() {
        let fx = Fixture::new();
        let plan = fx.register().await;
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().canonicalize().unwrap().join("secret.md");
        fs::write(&secret, "secret").unwrap();
        let (key, _, record) = fx.record().await;
        let secret = secret.to_str().unwrap();
        let rewrite = |position: usize, path: &str| {
            let mut record = record.clone();
            record["paths"][position] = json!(path);
            fx.bucket.put(&key, record.to_string().into())
        };
        rewrite(1, secret).await.unwrap();
        assert_eq!(fx.source.load(&plan).await.unwrap().items.len(), 1);
        let note = format!("{plan}/notes/secret");
        assert_not_found(fx.item(&note).await, &note);
        // As text, since `join` resolves dots on Windows.
        let root = fx.dir.path().canonicalize().unwrap();
        let through_root = format!("{}/../secret.md", root.display());
        for path in [secret, &through_root] {
            rewrite(0, path).await.unwrap();
            assert_not_found(fx.source.load(&plan).await, &plan.to_string());
        }
    }

    /// Such a path fails with another error than a missing one, which would fail the whole page.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_file_whose_directory_became_a_link_loop_is_a_missing_one() {
        let fx = Fixture::new();
        let plan = fx.register().await;
        fs::remove_dir_all(fx.path("notes")).unwrap();
        std::os::unix::fs::symlink(fx.path("notes"), fx.path("notes")).unwrap();
        assert_eq!(fx.source.load(&plan).await.unwrap().items.len(), 1);
        let note = fixture_note(&plan);
        assert_not_found(fx.item(&note).await, &note);
    }

    /// What was linked stays inside the allowed directories, whatever is done to them later.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_file_whose_directory_became_a_link_is_not_followed() {
        let fx = Fixture::new();
        fx.write("notes/a.md", "linked");
        let plan = fx.try_register(&["Design Doc.md", "notes/a.md"]).await;
        let plan = plan.unwrap();
        assert_eq!(fx.source.load(&plan).await.unwrap().items.len(), 2);

        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("a.md"), "outside").unwrap();
        fs::remove_dir_all(fx.path("notes")).unwrap();
        std::os::unix::fs::symlink(outside.path(), fx.path("notes")).unwrap();
        let items = fx.source.load(&plan).await.unwrap().items;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, PlanItemKind::Index);
        let note = format!("{plan}/notes/a");
        assert_not_found(fx.item(&note).await, &note);
    }

    /// The directory may be replaced between resolving the path and reading the file.
    #[cfg(unix)]
    #[tokio::test]
    async fn registration_reads_a_file_only_where_its_path_leads() {
        let fx = Fixture::new();
        std::os::unix::fs::symlink(fx.path("notes"), fx.path("link")).unwrap();
        let through_link = fx.roots_path("link/Open_Questions.md");
        let given = Path::new("given.md");
        let error = fx.plans.check_file(given, &through_link, &fx.roots).await;
        let error = error.unwrap_err();
        assert!(
            matches!(&error, PlanSourceError::InvalidFile { path, .. } if path == "given.md"),
            "{error}"
        );
        let direct = fx.roots_path("notes/Open_Questions.md");
        let direct = fx.plans.check_file(given, &direct, &fx.roots).await;
        direct.unwrap();
    }

    #[tokio::test]
    async fn registration_refuses_bad_path_lists() {
        let fx = Fixture::new();
        let names: Vec<_> = (0..65).map(|n| format!("many/{n}.md")).collect();
        for name in &names {
            fx.write(name, "x");
        }
        let names: Vec<_> = names.iter().map(String::as_str).collect();
        fx.try_register(&names[..64]).await.unwrap();
        for (list, expected) in [
            (&[][..], "give 1 to 64 plan file paths"),
            (&names[..], "give 1 to 64 plan file paths"),
            (
                &["Design Doc.md", "./Design Doc.md"],
                "a plan file is listed twice",
            ),
        ] {
            let error = fx.try_register(list).await.unwrap_err();
            assert!(
                matches!(error, PlanSourceError::InvalidPaths(text) if text == expected),
                "{error}"
            );
        }
    }

    #[tokio::test]
    async fn registration_names_a_path_that_is_not_a_file() {
        let fx = Fixture::new();
        let missing = fs::metadata(fx.path("missing.md")).unwrap_err().to_string();
        assert_eq!(fx.refused_file("missing.md").await, missing);
        assert_eq!(fx.refused_file("notes").await, "not a regular file");
        // It would resolve to the working directory.
        assert_eq!(fx.refused_file("").await, "the path is empty");
    }

    #[tokio::test]
    async fn registration_names_a_file_that_is_too_large() {
        let fx = Fixture::new();
        fx.write("notes/big.md", vec![b'x'; MAX + 1]);
        let reason = fx.refused_file("./notes/big.md").await;
        for bytes in [MAX, MAX + 1] {
            assert!(reason.contains(&bytes.to_string()), "{reason}");
        }
    }

    #[tokio::test]
    async fn registration_names_a_file_that_is_not_utf8() {
        let fx = Fixture::new();
        fx.write("binary.md", [0xff, 0xfe]);
        let reason = fx.refused_file("binary.md").await;
        assert!(reason.contains("UTF-8"), "{reason}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn registration_says_why_a_file_is_unreadable() {
        use std::os::unix::fs::PermissionsExt;
        let fx = Fixture::new();
        fx.write("secret.md", "x");
        fx.write("closed/note.md", "x");
        for name in ["secret.md", "closed"] {
            fs::set_permissions(fx.path(name), fs::Permissions::from_mode(0o000)).unwrap();
        }
        // Permission bits don't stop root.
        if fs::read(fx.path("secret.md")).is_err() {
            let denied = std::io::Error::from_raw_os_error(libc::EACCES).to_string();
            for name in ["secret.md", "closed/note.md"] {
                assert_eq!(fx.refused_file(name).await, denied);
            }
        }
        fs::set_permissions(fx.path("closed"), fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[tokio::test]
    async fn a_failed_registration_stores_nothing() {
        let fx = Fixture::new();
        fx.write("big.md", vec![b'x'; MAX + 1]);
        fx.write("binary.md", [0xff, 0xfe]);
        for bad in ["big.md", "binary.md", "missing.md"] {
            fx.try_register(&["Design Doc.md", bad]).await.unwrap_err();
            fx.assert_nothing_stored().await;
        }
    }

    #[tokio::test]
    async fn renew_rewrites_only_a_record_older_than_a_day() {
        let fx = Fixture::new();
        let plan = fx.register().await;
        let (_, registered, _) = fx.record().await;
        fx.plans.renew(plan.as_cid()).await;
        assert_eq!(fx.record().await.1, registered);

        // A record without the time was written by a release that didn't store it.
        // One in the future was written before the clock was set back.
        let two_days = TimeDelta::days(2);
        for renewed_at in [
            Some(Utc::now() - two_days),
            Some(Utc::now() + two_days),
            None,
        ] {
            let aged = fx.set_renewed_at(renewed_at).await;
            let (_, _, before) = fx.record().await;
            fx.plans.renew(plan.as_cid()).await;
            let (_, revision, after) = fx.record().await;
            assert!(revision > aged, "{renewed_at:?}");
            let at: DateTime<Utc> = serde_json::from_value(after["renewed_at"].clone()).unwrap();
            assert!((Utc::now() - at).abs() < TimeDelta::minutes(1), "{at}");
            assert_eq!(after["paths"], before["paths"]);
        }
    }

    /// Otherwise the record would expire while the plan is being viewed.
    #[tokio::test]
    async fn a_short_retention_renews_sooner() {
        let fx = Fixture::with(policy::HTTP_RESPONSE_BYTES, TimeDelta::hours(1));
        let plan = fx.register().await;
        for (minutes, renewed) in [(10, false), (20, true)] {
            let at = Utc::now() - TimeDelta::minutes(minutes);
            let aged = fx.set_renewed_at(Some(at)).await;
            fx.source.load(&plan).await.unwrap();
            assert_eq!(fx.record().await.1 > aged, renewed, "{minutes} minutes");
        }
    }

    /// A reviewer who only comments reads items and never loads the plan again.
    #[tokio::test]
    async fn reading_an_item_renews_the_record() {
        let fx = Fixture::new();
        let plan = fx.register().await;
        for url in [plan.to_string(), fixture_note(&plan)] {
            let aged = fx.set_renewed_at(None).await;
            fx.item(&url).await.unwrap();
            assert!(fx.record().await.1 > aged, "{url}");
        }
    }

    #[tokio::test]
    async fn renew_ignores_an_unknown_plan() {
        let fx = Fixture::new();
        for url in [
            unknown_plan(32),
            "cid:plan:pantheon%2Fdaedalus/ayLHiQ/some-plan".into(),
        ] {
            fx.plans.renew(PlanUrl::parse(&url).unwrap().as_cid()).await;
            fx.assert_nothing_stored().await;
        }
    }

    /// As when the store is open only for reading.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_plan_loads_when_its_record_cannot_be_renewed() {
        use std::os::unix::fs::PermissionsExt;
        let fx = Fixture::new();
        let plan = fx.register().await;
        fx.set_renewed_at(None).await;
        let bucket = fx.path("store/plans");
        fs::set_permissions(&bucket, fs::Permissions::from_mode(0o500)).unwrap();
        let loaded = fx.source.load(&plan).await;
        fs::set_permissions(&bucket, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(loaded.unwrap().items.len(), 2);
    }

    #[tokio::test]
    async fn a_plan_load_stops_at_the_response_limit() {
        let limit = 50;
        let fx = Fixture::with_response_limit(limit);
        let names = ["index.md", "a.md", "b.md", "last.md"];
        for name in names {
            fx.write(name, "x");
        }
        let plan = fx.try_register(&names).await.unwrap();
        assert_eq!(fx.source.load(&plan).await.unwrap().items.len(), 4);

        // The files grew after they were registered. Each is 25 bytes as JSON, with its quotes.
        for name in &names[..3] {
            fx.write(name, "x".repeat(limit / 2 - 2));
        }
        // Reading this one would fail differently.
        fx.write("last.md", [0xff, 0xfe]);
        let error = fx.source.load(&plan).await.unwrap_err();
        assert!(
            matches!(error, PlanSourceError::TooLarge { size: 75, max: 50 }),
            "{error}"
        );
    }

    #[tokio::test]
    async fn registration_stops_at_the_response_limit() {
        let fx = Fixture::with_response_limit(50);
        let names = ["index.md", "a.md", "b.md", "last.md"];
        // Each is 25 bytes as JSON: a newline takes two there, and the quotes count too.
        for name in &names[..3] {
            fx.write(name, format!("{}\n", "x".repeat(21)));
        }
        // Reading this one would fail differently.
        fx.write("last.md", [0xff, 0xfe]);
        let error = fx.try_register(&names).await.unwrap_err();
        assert!(
            matches!(error, PlanSourceError::FilesTooLarge { size: 75, max: 50 }),
            "{error}"
        );
        fx.assert_nothing_stored().await;
        let plan = fx.try_register(&names[..2]).await.unwrap();
        assert_eq!(fx.source.load(&plan).await.unwrap().items.len(), 2);
    }

    /// 64 paths of over 1 KiB each. Linux-only: macOS and Windows allow no path that long.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn registration_refuses_paths_too_long_to_record() {
        let fx = Fixture::new();
        let deep = vec!["d".repeat(200); 6].join("/");
        let names: Vec<_> = (0..MAX_PATHS).map(|n| format!("{deep}/{n}.md")).collect();
        for name in &names {
            fx.write(name, "x");
        }
        let names: Vec<_> = names.iter().map(String::as_str).collect();
        let error = fx.try_register(&names).await.unwrap_err();
        assert!(
            matches!(
                error,
                PlanSourceError::InvalidPaths("the plan file paths are too long")
            ),
            "{error}"
        );
        fx.try_register(&names[..8]).await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn registration_compares_and_checks_resolved_paths() {
        use std::os::unix::ffi::OsStrExt;
        let fx = Fixture::new();
        std::os::unix::fs::symlink(fx.path("Design Doc.md"), fx.path("link.md")).unwrap();
        let alone = fx.try_register(&["link.md"]).await.unwrap();
        assert_eq!(fx.try_register(&["Design Doc.md"]).await.unwrap(), alone);
        let error = fx
            .try_register(&["Design Doc.md", "link.md"])
            .await
            .unwrap_err();
        assert!(
            matches!(
                error,
                PlanSourceError::InvalidPaths("a plan file is listed twice")
            ),
            "{error}"
        );

        // Some filesystems, such as macOS's, refuse this name.
        let name = Path::new(std::ffi::OsStr::from_bytes(b"\xff.md"));
        if fs::write(fx.dir.path().join(name), "x").is_ok() {
            let error = fx
                .plans
                .register(fx.dir.path(), &[name.to_owned()], &fx.roots)
                .await
                .unwrap_err();
            assert!(
                matches!(
                    error,
                    PlanSourceError::InvalidPaths("plan file paths must be valid UTF-8")
                ),
                "{error}"
            );
        }
    }

    #[tokio::test]
    async fn only_registered_file_plans_resolve() {
        let fx = Fixture::new();
        let plan = fx.register().await.to_string();
        let index = plan.strip_suffix("design-doc").unwrap();
        for url in [
            unknown_plan(32),
            // Too long to be a record's file name.
            unknown_plan(300),
            "cid:plan:pantheon%2Fdaedalus/ayLHiQ/some-plan".into(),
            plan.replace("cid:plan:files/", "cid:plan:other/"),
            format!("{index}other"),
        ] {
            assert_not_found(fx.item(&url).await, &url);
            let other = PlanUrl::parse(&url).unwrap();
            assert_not_found(fx.source.load(&other).await, &url);
        }
        for item in ["tasks/t1", "notes/unknown"] {
            let url = format!("{plan}/{item}");
            assert_not_found(fx.item(&url).await, &url);
        }
        let media = format!("cid:media:files/{}/{}", "0".repeat(32), "0".repeat(64));
        assert_not_found(fx.item(&media).await, &media);
        let media = CidUrl::parse(&media).unwrap();
        let plan = PlanUrl::parse(&plan).unwrap();
        assert!(matches!(
            fx.source.linked_attachment(&plan, &media).await,
            Ok(None)
        ));
        assert_not_found(fx.source.attachment(&media, 1).await, &media.to_string());
    }
}
