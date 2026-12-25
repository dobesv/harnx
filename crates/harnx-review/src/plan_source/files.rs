// SPDX-License-Identifier: MIT OR Apache-2.0

//! [`FilePlanSource`]: plans that are lists of local files.
//!
//! A plan exists once [`FilePlans::register`] has recorded its paths, and only those paths are
//! ever read. The first file is the plan's index and the rest are its notes. Their content is read
//! from disk on every request, so an edit shows up on the next load.

use super::{
    AttachmentBytes, AttachmentInfo, ItemContent, PlanContent, PlanItemKind, PlanSource,
    PlanSourceError, PlanUrl,
};
use crate::reviews::bucket::KvBucket;
use anyhow::Context as _;
use async_trait::async_trait;
use disk::{blocking, canonical_file, PlanFile};
use harnx_core::cid_url::CidUrl;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
};

mod disk;

/// The agent segment of every file plan's URL.
const AGENT: &str = "files";
const MAX_PATHS: usize = 64;
/// Hex characters of the path list's hash that make up the URL's session segment.
const SESSION_CHARS: usize = 32;
const RECORD_VERSION: u32 = 1;
/// The largest record of a file plan's paths, which the plans bucket is opened with.
pub(crate) const PLAN_RECORD_BYTES: usize = 64 * 1024;

/// Which local files make up each file plan. A plan exists once its path list is registered.
pub struct FilePlans {
    bucket: Arc<dyn KvBucket>,
    max_file_bytes: usize,
}

/// What the bucket holds for a plan.
#[derive(Serialize, Deserialize)]
struct Record {
    v: u32,
    slug: String,
    /// Canonical paths, the index first.
    paths: Vec<String>,
}

impl FilePlans {
    pub fn new(bucket: Arc<dyn KvBucket>, max_file_bytes: usize) -> Self {
        Self {
            bucket,
            max_file_bytes,
        }
    }

    /// Records `paths` (the first is the index, the rest are notes, in order) and returns the
    /// plan's URL. Relative paths are resolved against `cwd`. Registering the same canonical
    /// list again returns the same URL and renews the record.
    pub async fn register(
        &self,
        cwd: &Path,
        paths: &[PathBuf],
    ) -> Result<PlanUrl, PlanSourceError> {
        if !(1..=MAX_PATHS).contains(&paths.len()) {
            return Err(PlanSourceError::InvalidPaths(
                "give 1 to 64 plan file paths",
            ));
        }
        let mut canonical = Vec::with_capacity(paths.len());
        for path in paths {
            let resolved = canonical_file(&cwd.join(path), path).await?;
            if canonical.contains(&resolved) {
                return Err(PlanSourceError::InvalidPaths("a plan file is listed twice"));
            }
            canonical.push(resolved);
        }
        let session = session_of(&canonical)?;
        let slug = slug(&canonical[0], "plan");
        let plan = PlanUrl::parse(&format!("cid:plan:{AGENT}/{session}/{slug}"))?;
        let record = Record {
            v: RECORD_VERSION,
            slug,
            paths: canonical,
        };
        let value = json(&record)?;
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

    /// The files of the plan that `url` names an item of, the index first.
    async fn files(&self, url: &CidUrl) -> Result<Vec<PlanFile>, PlanSourceError> {
        let not_found = || PlanSourceError::NotFound(url.to_string());
        let (session, slug) = file_plan(url).ok_or_else(not_found)?;
        let value = self
            .bucket
            .get(&record_key(session))
            .await
            .map_err(|_| PlanSourceError::Unavailable)?
            .and_then(|entry| entry.value)
            .ok_or_else(not_found)?;
        let record = decode(&value).map_err(PlanSourceError::Read)?;
        // The slug isn't part of the key; checking it keeps one plan at one URL.
        if record.slug != slug {
            return Err(not_found());
        }
        Ok(plan_files(
            &format!("cid:plan:{AGENT}/{session}/{slug}"),
            record.paths,
        ))
    }

    async fn read(&self, file: PlanFile) -> Result<ItemContent, PlanSourceError> {
        let max = self.max_file_bytes;
        blocking(move || file.read(max)).await
    }
}

/// [`PlanSource`] over registered file plans. Knows no other plan.
pub struct FilePlanSource {
    plans: Arc<FilePlans>,
}

impl FilePlanSource {
    pub fn new(plans: Arc<FilePlans>) -> Self {
        Self { plans }
    }
}

#[async_trait]
impl PlanSource for FilePlanSource {
    async fn load(&self, plan: &PlanUrl) -> Result<PlanContent, PlanSourceError> {
        let mut items = Vec::new();
        for file in self.plans.files(plan.as_cid()).await? {
            let kind = file.kind;
            match self.plans.read(file).await {
                Ok(item) => items.push(item),
                // The rest of the plan can still be reviewed without this note.
                Err(PlanSourceError::NotFound(_)) if kind == PlanItemKind::Note => (),
                Err(error) => return Err(error),
            }
        }
        Ok(PlanContent {
            plan_url: plan.to_string(),
            items,
            attachments: Vec::new(),
        })
    }

    /// File plans have no attachments.
    async fn linked_attachment(
        &self,
        _: &PlanUrl,
        _: &CidUrl,
    ) -> Result<Option<AttachmentInfo>, PlanSourceError> {
        Ok(None)
    }

    async fn item(&self, url: &CidUrl) -> Result<ItemContent, PlanSourceError> {
        let text = url.to_string();
        let files = self.plans.files(url).await?;
        match files.into_iter().find(|file| file.url == text) {
            Some(file) => self.plans.read(file).await,
            None => Err(PlanSourceError::NotFound(text)),
        }
    }

    async fn attachment(&self, url: &CidUrl, _: u64) -> Result<AttachmentBytes, PlanSourceError> {
        Err(PlanSourceError::NotFound(url.to_string()))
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

fn record_key(session: &str) -> String {
    format!("f.{session}")
}

fn json(value: &impl Serialize) -> Result<Vec<u8>, PlanSourceError> {
    serde_json::to_vec(value).map_err(|error| PlanSourceError::Read(error.into()))
}

fn decode(value: &[u8]) -> anyhow::Result<Record> {
    let record: Record = serde_json::from_slice(value).context("unreadable plan record")?;
    anyhow::ensure!(
        record.v == RECORD_VERSION,
        "unknown plan record version {}",
        record.v
    );
    Ok(record)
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
    use crate::reviews::bucket::files::FileStore;
    use std::{fs, time::Duration};

    const MAX: usize = 64;

    struct Fixture {
        dir: tempfile::TempDir,
        plans: Arc<FilePlans>,
        source: FilePlanSource,
    }

    impl Fixture {
        /// An index and one note, written but not registered.
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let store =
                FileStore::open(&dir.path().join("store"), Duration::from_secs(60)).unwrap();
            let bucket = store.bucket("plans", PLAN_RECORD_BYTES).unwrap();
            let plans = Arc::new(FilePlans::new(bucket, MAX));
            let source = FilePlanSource::new(plans.clone());
            let fx = Self { dir, plans, source };
            fx.write("Design Doc.md", "intro\n# The design \nmore\n");
            fx.write("notes/Open_Questions.md", "Why?\n");
            fx
        }

        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        fn write(&self, name: &str, content: impl AsRef<[u8]>) {
            let path = self.path(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }

        async fn try_register(&self, names: &[&str]) -> Result<PlanUrl, PlanSourceError> {
            let paths: Vec<_> = names.iter().map(PathBuf::from).collect();
            self.plans.register(self.dir.path(), &paths).await
        }

        async fn register(&self) -> PlanUrl {
            self.try_register(&["Design Doc.md", "notes/Open_Questions.md"])
                .await
                .unwrap()
        }

        async fn item(&self, url: &str) -> Result<ItemContent, PlanSourceError> {
            self.source.item(&CidUrl::parse(url).unwrap()).await
        }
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
            fx.plans.register(Path::new("/"), &absolute).await.unwrap(),
            plan
        );
        let respelled = ["./Design Doc.md", "notes/../notes/./Open_Questions.md"];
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
        assert_eq!(note.url, format!("{plan}/notes/open-questions"));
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
        let note = format!("{plan}/notes/open-questions");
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
        for bad in ["notes", "missing.md"] {
            assert_not_found(fx.try_register(&["Design Doc.md", bad]).await, bad);
        }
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
                .register(fx.dir.path(), &[name.to_owned()])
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
            format!("cid:plan:files/{}/x", "0".repeat(32)),
            // Too long to be a record's file name.
            format!("cid:plan:files/{}/x", "0".repeat(300)),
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
