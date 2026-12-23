//! Index-free discovery. Scan the whole eligible corpus before selecting passages.
use super::handlers::{open_search_target, SearchTarget};
use super::ranking::{self, Query};
use super::{
    internal_error, invalid_params, Arc, CallToolResult, ErrorData, Path, PathBuf,
    ResolvedAllowlist, ResultStyle, SearchFilesParams,
};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

mod output;
mod passage;
mod scan;

const DEFAULT_HITS: usize = 5;
const MAX_HITS: usize = 100;
const MAX_CONTEXT: usize = 20;
const TIME_LIMIT: Duration = Duration::from_secs(30);
static SLOTS: Semaphore = Semaphore::const_new(2);

struct Budget {
    cancelled: CancellationToken,
    deadline: Instant,
}

impl Budget {
    fn check(&self) -> Result<(), ErrorData> {
        if self.cancelled.is_cancelled() {
            return Err(internal_error("ranked search cancelled"));
        }
        if Instant::now() >= self.deadline {
            return Err(exhausted("30 seconds"));
        }
        Ok(())
    }
}

fn exhausted(limit: &str) -> ErrorData {
    internal_error(format!(
        "ranked search exceeded {limit}. Narrow the search path."
    ))
}

pub(super) async fn search(
    path: PathBuf,
    params: SearchFilesParams,
    include: Option<glob::Pattern>,
    allowlist: Arc<ResolvedAllowlist>,
    style: ResultStyle,
) -> Result<CallToolResult, ErrorData> {
    let budget = Budget {
        cancelled: CancellationToken::new(),
        deadline: Instant::now() + TIME_LIMIT,
    };
    // Dropping an awaiting task does not abort spawn_blocking. Have the worker
    // observe cancellation and hold its own permit until it actually stops.
    let _cancel = budget.cancelled.clone().drop_guard();
    let permit = tokio::time::timeout(TIME_LIMIT, SLOTS.acquire())
        .await
        .map_err(|_| exhausted("30 seconds"))?
        .map_err(|_| internal_error("ranked search unavailable"))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let query = Query::new(&params.pattern, params.ignore_case.unwrap_or(true))
            .map_err(invalid_params)?;
        let path = super::search_input::canonical_root(&path, &allowlist)?;
        let target = open_search_target(&path, params.path.as_deref().unwrap_or("workspace"))?;
        let job = Search {
            path,
            params,
            allowlist,
            query,
            budget,
        };
        job.run(target, include.as_ref(), style)
    })
    .await
    .map_err(|err| internal_error(format!("ranked search failed: {err}")))?
}

struct Search {
    path: PathBuf,
    params: SearchFilesParams,
    allowlist: Arc<ResolvedAllowlist>,
    query: Query,
    budget: Budget,
}

impl Search {
    fn run(
        &self,
        target: SearchTarget,
        include: Option<&glob::Pattern>,
        style: ResultStyle,
    ) -> Result<CallToolResult, ErrorData> {
        let (docs, direct) = match target {
            SearchTarget::File(bytes) => {
                let name = Path::new(self.path.file_name().unwrap_or_default());
                (vec![self.query.scan(name, &bytes)], Some(bytes))
            }
            SearchTarget::Dir(dir) => (self.scan(dir, include)?, None),
        };
        let limit = self
            .params
            .max_results
            .unwrap_or(DEFAULT_HITS)
            .min(MAX_HITS);
        let selected = ranking::select(docs, limit);
        let result = self.render(selected, direct.as_deref(), style)?;
        self.budget.check()?;
        Ok(result)
    }
}
