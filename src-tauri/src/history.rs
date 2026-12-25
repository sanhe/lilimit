//! Token history from the session logs Codex and Claude Code keep on this
//! machine.
//!
//! A month of logs can be tens of gigabytes, so nothing is read twice: every
//! file has a cursor, and only bytes appended since the last pass are parsed.
//! Cursors and token counts are saved in the lilimit config directory. That
//! cache holds dates, model names, token counts, and hashes; session paths
//! (which contain project names) and message ids are never written to it.
//! Costs are not stored either, so a price update applies to old usage too.

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    fs,
    io::{self, Read, Seek, SeekFrom},
    ops::ControlFlow,
    path::{Path, PathBuf},
    sync::{mpsc, Mutex, OnceLock},
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

use chrono::{DateTime, Days, Local, NaiveDate};
use memchr::{memchr, memchr_iter, memmem, memrchr};
use serde::{de::IgnoredAny, Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::pricing::{
    claude_cost_usd, codex_cost_usd, normalize_claude_model, normalize_codex_model, ClaudeTokens,
    CodexTokens, CODEX_LONG_CONTEXT_TOKENS,
};

/// Days of usage shown, today included.
pub const HISTORY_DAYS: u64 = 30;
const CACHE_VERSION: u32 = 1;
const CODEX_CACHE_FILE: &str = "codex.json";
const CLAUDE_CACHE_FILE: &str = "claude.json";
const MAX_WALK_DEPTH: usize = 10;
const READ_BLOCK_BYTES: usize = 1024 * 1024;
const MAX_LINE_BYTES: usize = 64 * 1024 * 1024;
/// Compressed logs shrink roughly this much; only used to weigh progress.
const ZSTD_RATIO: u64 = 6;
/// A forked or sub-agent session starts by repeating its parent's last token
/// count. Counts this close to the session start are that copy, not new usage.
const FORK_REPLAY_MS: i64 = 1_000;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct HistoryRoots {
    pub codex: Vec<PathBuf>,
    pub claude: Vec<PathBuf>,
}

// ---------------------------------------------------------------------------
// Summaries shown in the UI
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderHistory {
    /// The local day the summary was made on, which is what "today" refers to.
    pub as_of: NaiveDate,
    /// Share of the logs read so far, 0 to 1. Below 1 the numbers still grow.
    pub progress: f64,
    pub today: PeriodUsage,
    pub week: PeriodUsage,
    pub month: PeriodUsage,
    pub daily: Vec<DayUsage>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeriodUsage {
    pub tokens: i64,
    #[serde(rename = "costUSD")]
    pub cost_usd: f64,
    /// Tokens of models without a known price. When this is not zero the cost
    /// is a lower bound.
    pub unpriced_tokens: i64,
    /// Most expensive first.
    pub models: Vec<ModelUsage>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelUsage {
    pub model: String,
    pub tokens: i64,
    #[serde(rename = "costUSD")]
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DayUsage {
    pub day: NaiveDate,
    pub tokens: i64,
    #[serde(rename = "costUSD")]
    pub cost_usd: f64,
}

#[derive(Default)]
struct SummaryBuilder<'a> {
    cells: HashMap<(NaiveDate, &'a str), (i64, f64, bool)>,
}

impl<'a> SummaryBuilder<'a> {
    fn add(&mut self, day: NaiveDate, model: &'a str, tokens: i64, cost: Option<f64>) {
        let cell = self.cells.entry((day, model)).or_insert((0, 0.0, false));
        cell.0 = cell.0.saturating_add(tokens.max(0));
        if let Some(cost) = cost {
            cell.1 += cost;
            cell.2 = true;
        }
    }

    fn period(&self, since: NaiveDate) -> PeriodUsage {
        let mut models: HashMap<&str, (i64, f64, bool)> = HashMap::new();
        for ((day, model), (tokens, cost, priced)) in &self.cells {
            if *day < since {
                continue;
            }
            let entry = models.entry(model).or_insert((0, 0.0, false));
            entry.0 = entry.0.saturating_add(*tokens);
            entry.1 += cost;
            entry.2 |= priced;
        }
        let mut period = PeriodUsage::default();
        for (model, (tokens, cost, priced)) in models {
            period.tokens = period.tokens.saturating_add(tokens);
            period.cost_usd += cost;
            if !priced {
                period.unpriced_tokens = period.unpriced_tokens.saturating_add(tokens);
            }
            period.models.push(ModelUsage {
                model: model.to_string(),
                tokens,
                cost_usd: priced.then_some(cost),
            });
        }
        period.models.sort_by(|a, b| {
            b.cost_usd
                .unwrap_or(-1.0)
                .total_cmp(&a.cost_usd.unwrap_or(-1.0))
                .then_with(|| b.tokens.cmp(&a.tokens))
                .then_with(|| a.model.cmp(&b.model))
        });
        period
    }

    fn finish(self, today: NaiveDate, progress: f64) -> ProviderHistory {
        let mut daily: BTreeMap<NaiveDate, (i64, f64)> = BTreeMap::new();
        for ((day, _), (tokens, cost, _)) in &self.cells {
            let entry = daily.entry(*day).or_default();
            entry.0 = entry.0.saturating_add(*tokens);
            entry.1 += cost;
        }
        ProviderHistory {
            as_of: today,
            progress,
            today: self.period(today),
            week: self.period(days_before(today, 6)),
            month: self.period(window_start(today)),
            daily: daily
                .into_iter()
                .map(|(day, (tokens, cost_usd))| DayUsage {
                    day,
                    tokens,
                    cost_usd,
                })
                .collect(),
        }
    }
}

fn days_before(day: NaiveDate, days: u64) -> NaiveDate {
    day.checked_sub_days(Days::new(days)).unwrap_or(day)
}

fn window_start(today: NaiveDate) -> NaiveDate {
    days_before(today, HISTORY_DAYS - 1)
}

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------

/// How far a log file has been read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
struct Cursor {
    /// Size and modification time when the file was last read to its end.
    size: u64,
    modified_ms: u64,
    /// Bytes consumed, counted after decompression.
    offset: u64,
    #[serde(default)]
    compressed: bool,
}

impl Cursor {
    fn is_current(&self, file: &LogFile) -> bool {
        self.size == file.size
            && self.modified_ms == file.modified_ms
            && self.compressed == file.compressed
    }

    /// Logs only grow. Anything else means the file was replaced and has to be
    /// read from the start.
    fn is_replaced(&self, file: &LogFile) -> bool {
        if self.compressed || file.compressed {
            return false;
        }
        file.size < self.offset || (self.size == file.size && self.modified_ms != file.modified_ms)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct CodexFile {
    cursor: Cursor,
    parser: CodexParser,
    usage: Vec<CodexBucket>,
}

/// Requests of one session with the same day, model, and price tier.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct CodexBucket {
    day: NaiveDate,
    model: String,
    long_context: bool,
    input: i64,
    cached: i64,
    cache_write: i64,
    output: i64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ClaudeMessage {
    model: u16,
    fast: bool,
    input: u32,
    cache_read: u32,
    cache_write_5m: u32,
    cache_write_1h: u32,
    output: u32,
}

impl ClaudeMessage {
    fn tokens(&self) -> ClaudeTokens {
        ClaudeTokens {
            input: self.input.into(),
            cache_read: self.cache_read.into(),
            cache_write_5m: self.cache_write_5m.into(),
            cache_write_1h: self.cache_write_1h.into(),
            output: self.output.into(),
        }
    }
}

#[derive(Debug, Default)]
struct ClaudeDay {
    /// Keyed by message, because one message is logged several times: once per
    /// content block while it streams, and again in resumed or forked sessions.
    messages: HashMap<u64, ClaudeMessage>,
    unsaved: bool,
}

#[derive(Debug, Default)]
pub struct HistoryStore {
    dir: PathBuf,
    codex: HashMap<u64, CodexFile>,
    codex_unsaved: bool,
    claude_files: HashMap<u64, Cursor>,
    claude_files_unsaved: bool,
    claude_models: Vec<String>,
    claude_days: BTreeMap<NaiveDate, ClaudeDay>,
    codex_progress: f64,
    claude_progress: f64,
}

#[derive(Serialize, Deserialize)]
struct CodexCache {
    version: u32,
    files: HashMap<u64, CodexFile>,
}

#[derive(Serialize, Deserialize)]
struct ClaudeCache {
    version: u32,
    files: HashMap<u64, Cursor>,
    /// Messages saved per day, to notice a missing or damaged day file.
    days: BTreeMap<NaiveDate, usize>,
}

/// `[key, model, fast, input, cache read, 5m write, 1h write, output]`
type ClaudeRow = (u64, u16, bool, u32, u32, u32, u32, u32);

#[derive(Serialize, Deserialize)]
struct ClaudeDayCache {
    version: u32,
    models: Vec<String>,
    messages: Vec<ClaudeRow>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScanProgress {
    pub complete: bool,
}

impl HistoryStore {
    /// Opens the cache in `dir`. A missing or unreadable cache only means the
    /// logs are read again.
    pub fn load(dir: PathBuf) -> Self {
        let mut store = Self {
            dir,
            ..Self::default()
        };
        if let Some(cache) = read_json::<CodexCache>(&store.dir.join(CODEX_CACHE_FILE))
            .filter(|cache| cache.version == CACHE_VERSION)
        {
            store.codex = cache.files;
        }
        if let Some(cache) = read_json::<ClaudeCache>(&store.dir.join(CLAUDE_CACHE_FILE))
            .filter(|cache| cache.version == CACHE_VERSION)
        {
            let loaded = cache
                .days
                .iter()
                .all(|(day, messages)| store.load_claude_day(*day) >= Some(*messages));
            if loaded {
                store.claude_files = cache.files;
            }
        }
        store
    }

    fn claude_day_path(&self, day: NaiveDate) -> PathBuf {
        self.dir.join(format!("claude-{day}.json"))
    }

    fn load_claude_day(&mut self, day: NaiveDate) -> Option<usize> {
        let cache = read_json::<ClaudeDayCache>(&self.claude_day_path(day))
            .filter(|cache| cache.version == CACHE_VERSION)?;
        let models = cache
            .models
            .iter()
            .map(|model| self.claude_model_index(model))
            .collect::<Vec<_>>();
        let mut messages = HashMap::with_capacity(cache.messages.len());
        for (key, model, fast, input, cache_read, cache_write_5m, cache_write_1h, output) in
            cache.messages
        {
            messages.insert(
                key,
                ClaudeMessage {
                    model: *models.get(usize::from(model))?,
                    fast,
                    input,
                    cache_read,
                    cache_write_5m,
                    cache_write_1h,
                    output,
                },
            );
        }
        let count = messages.len();
        self.claude_days.insert(
            day,
            ClaudeDay {
                messages,
                unsaved: false,
            },
        );
        Some(count)
    }

    fn claude_model_index(&mut self, model: &str) -> u16 {
        let index = self
            .claude_models
            .iter()
            .position(|known| known == model)
            .unwrap_or_else(|| {
                self.claude_models.push(model.to_string());
                self.claude_models.len() - 1
            });
        u16::try_from(index).unwrap_or(u16::MAX)
    }

    /// Writes what changed since the last save.
    pub fn save(&mut self) -> Result<(), String> {
        if self.codex_unsaved {
            let cache = CodexCache {
                version: CACHE_VERSION,
                files: self.codex.clone(),
            };
            let contents = serde_json::to_string(&cache).map_err(|error| error.to_string())?;
            crate::write_atomic(&self.dir.join(CODEX_CACHE_FILE), &contents, 0o600)?;
            self.codex_unsaved = false;
        }

        // Day files go first: if lilimit stops in between, the old cursors make
        // it read the same messages again, which changes nothing.
        let unsaved = self
            .claude_days
            .iter()
            .filter(|(_, day)| day.unsaved)
            .map(|(day, _)| *day)
            .collect::<Vec<_>>();
        for day in unsaved {
            let cache = ClaudeDayCache {
                version: CACHE_VERSION,
                models: self.claude_models.clone(),
                messages: self.claude_days[&day]
                    .messages
                    .iter()
                    .map(|(key, message)| {
                        (
                            *key,
                            message.model,
                            message.fast,
                            message.input,
                            message.cache_read,
                            message.cache_write_5m,
                            message.cache_write_1h,
                            message.output,
                        )
                    })
                    .collect(),
            };
            let contents = serde_json::to_string(&cache).map_err(|error| error.to_string())?;
            crate::write_atomic(&self.claude_day_path(day), &contents, 0o600)?;
            if let Some(day) = self.claude_days.get_mut(&day) {
                day.unsaved = false;
            }
        }
        if self.claude_files_unsaved {
            let cache = ClaudeCache {
                version: CACHE_VERSION,
                files: self.claude_files.clone(),
                days: self
                    .claude_days
                    .iter()
                    .map(|(day, usage)| (*day, usage.messages.len()))
                    .collect(),
            };
            let contents = serde_json::to_string(&cache).map_err(|error| error.to_string())?;
            crate::write_atomic(&self.dir.join(CLAUDE_CACHE_FILE), &contents, 0o600)?;
            self.claude_files_unsaved = false;
        }
        Ok(())
    }

    /// Reads new log data, most recently used files first, until everything is
    /// read or `budget` is spent.
    pub fn scan(
        &mut self,
        roots: &HistoryRoots,
        today: NaiveDate,
        threads: usize,
        budget: Duration,
    ) -> ScanProgress {
        let since = window_start(today);
        let codex_files = codex_log_files(&roots.codex, since);
        let claude_files = claude_log_files(&roots.claude, since);
        self.forget_before(since, &codex_files, &claude_files);

        let mut jobs = Vec::new();
        for file in &codex_files {
            let state = self.codex.get(&file.key);
            if state.is_some_and(|state| state.cursor.is_current(file)) {
                continue;
            }
            let state = state
                .filter(|state| !state.cursor.is_replaced(file))
                .cloned()
                .unwrap_or_default();
            jobs.push((file, Job::Codex(state)));
        }
        for file in &claude_files {
            let cursor = self.claude_files.get(&file.key);
            if cursor.is_some_and(|cursor| cursor.is_current(file)) {
                continue;
            }
            let cursor = cursor
                .filter(|cursor| !cursor.is_replaced(file))
                .copied()
                .unwrap_or_default();
            jobs.push((file, Job::Claude(cursor)));
        }
        jobs.sort_by_key(|(file, _)| file.modified_ms);

        let mut unfinished = jobs.len();
        let threads = threads.clamp(1, jobs.len().max(1));
        // Taken from the end, so the most recently used file comes first.
        let queue = Mutex::new(jobs);
        // Finding the files may take longer than the whole budget, so only the
        // reading counts. Every worker reads at least one block, which makes
        // each pass bring the scan closer to its end.
        let deadline = Instant::now() + budget;
        let (sender, results) = mpsc::channel();
        thread::scope(|scope| {
            for _ in 0..threads {
                let sender = sender.clone();
                let queue = &queue;
                scope.spawn(move || loop {
                    let job = queue
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .pop();
                    let Some((file, job)) = job else {
                        break;
                    };
                    let result = job.run(file, since, deadline);
                    if sender.send((file.key, result)).is_err() || Instant::now() >= deadline {
                        break;
                    }
                });
            }
            drop(sender);
            for (key, result) in results {
                if self.apply(key, result, since) {
                    unfinished -= 1;
                }
            }
        });

        self.codex_progress = read_share(&codex_files, |key| {
            self.codex.get(&key).map(|state| state.cursor)
        });
        self.claude_progress =
            read_share(&claude_files, |key| self.claude_files.get(&key).copied());
        ScanProgress {
            complete: unfinished == 0,
        }
    }

    /// Stores what one job read. Returns whether the file was read to its end.
    fn apply(&mut self, key: u64, result: JobResult, since: NaiveDate) -> bool {
        match result {
            JobResult::Codex { state, finished } => {
                self.codex.insert(key, state);
                self.codex_unsaved = true;
                finished
            }
            JobResult::Claude {
                cursor,
                usage,
                finished,
            } => {
                let models = usage
                    .models
                    .iter()
                    .map(|model| self.claude_model_index(model))
                    .collect::<Vec<_>>();
                for (key, day, mut message) in usage.messages {
                    message.model = models[usize::from(message.model)];
                    if day >= since {
                        self.record_claude_message(key, day, message);
                    }
                }
                self.claude_files.insert(key, cursor);
                self.claude_files_unsaved = true;
                finished
            }
        }
    }

    /// Keeps one entry per message: the largest, which is the final count.
    /// Earlier lines of a streaming message only have placeholder output.
    fn record_claude_message(&mut self, key: u64, day: NaiveDate, message: ClaudeMessage) {
        let known_day = self
            .claude_days
            .iter()
            .rev()
            .find(|(_, usage)| usage.messages.contains_key(&key))
            .map(|(day, _)| *day);
        let usage = self
            .claude_days
            .entry(known_day.unwrap_or(day))
            .or_default();
        let is_larger = usage
            .messages
            .get(&key)
            .is_none_or(|known| message.tokens().total() > known.tokens().total());
        if is_larger {
            usage.messages.insert(key, message);
            usage.unsaved = true;
        }
    }

    fn forget_before(&mut self, since: NaiveDate, codex: &[LogFile], claude: &[LogFile]) {
        // Codex usage belongs to its file, so a deleted or archived session
        // keeps counting until its days leave the window.
        let mut present = codex.iter().map(|file| file.key).collect::<Vec<_>>();
        present.sort_unstable();
        let before = self.codex.len();
        for state in self.codex.values_mut() {
            let buckets = state.usage.len();
            state.usage.retain(|bucket| bucket.day >= since);
            self.codex_unsaved |= state.usage.len() != buckets;
        }
        self.codex
            .retain(|key, state| !state.usage.is_empty() || present.binary_search(key).is_ok());
        self.codex_unsaved |= self.codex.len() != before;

        let mut present = claude.iter().map(|file| file.key).collect::<Vec<_>>();
        present.sort_unstable();
        let before = self.claude_files.len();
        self.claude_files
            .retain(|key, _| present.binary_search(key).is_ok());
        self.claude_files_unsaved |= self.claude_files.len() != before;

        let expired = self
            .claude_days
            .range(..since)
            .map(|(day, _)| *day)
            .collect::<Vec<_>>();
        for day in expired {
            self.claude_days.remove(&day);
            self.claude_files_unsaved = true;
            let _ = fs::remove_file(self.claude_day_path(day));
        }
    }

    /// `None` when there is no Codex usage in the window.
    pub fn codex_summary(&self, today: NaiveDate) -> Option<ProviderHistory> {
        let since = window_start(today);
        let mut summary = SummaryBuilder::default();
        for bucket in self.codex.values().flat_map(|state| &state.usage) {
            if bucket.day < since || bucket.day > today {
                continue;
            }
            let tokens = CodexTokens {
                input: bucket.input,
                cached: bucket.cached,
                cache_write: bucket.cache_write,
                output: bucket.output,
            };
            summary.add(
                bucket.day,
                &bucket.model,
                bucket.input.saturating_add(bucket.output),
                codex_cost_usd(&bucket.model, tokens, bucket.long_context, bucket.day),
            );
        }
        (!summary.cells.is_empty()).then(|| summary.finish(today, self.codex_progress))
    }

    /// `None` when there is no Claude usage in the window.
    pub fn claude_summary(&self, today: NaiveDate) -> Option<ProviderHistory> {
        let since = window_start(today);
        let mut summary = SummaryBuilder::default();
        for (day, usage) in self.claude_days.range(since..=today) {
            for message in usage.messages.values() {
                let Some(model) = self.claude_models.get(usize::from(message.model)) else {
                    continue;
                };
                let tokens = message.tokens();
                summary.add(
                    *day,
                    model,
                    tokens.total(),
                    claude_cost_usd(model, tokens, message.fast),
                );
            }
        }
        (!summary.cells.is_empty()).then(|| summary.finish(today, self.claude_progress))
    }
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn read_share(files: &[LogFile], cursor: impl Fn(u64) -> Option<Cursor>) -> f64 {
    let mut total = 0_u64;
    let mut read = 0_u64;
    for file in files {
        let weight = if file.compressed {
            file.size.saturating_mul(ZSTD_RATIO)
        } else {
            file.size
        };
        total = total.saturating_add(weight);
        read = read.saturating_add(match cursor(file.key) {
            Some(cursor) if cursor.is_current(file) => weight,
            Some(cursor) => cursor.offset.min(weight),
            None => 0,
        });
    }
    if total == 0 {
        return 1.0;
    }
    read as f64 / total as f64
}

// ---------------------------------------------------------------------------
// Finding log files
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct LogFile {
    key: u64,
    path: PathBuf,
    size: u64,
    modified_ms: u64,
    compressed: bool,
}

/// FNV-1a. Stable across versions and platforms, which the cache relies on.
fn stable_hash(parts: &[&[u8]]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for part in parts {
        // 0xff never occurs in UTF-8, so it separates the parts.
        for byte in part.iter().chain(&[0xff]) {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash
}

fn walk_files(root: &Path, depth: usize, visit: &mut dyn FnMut(PathBuf)) {
    let Some(depth) = depth.checked_sub(1) else {
        return;
    };
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk_files(&path, depth, visit);
        } else {
            visit(path);
        }
    }
}

fn log_file(path: PathBuf, key: u64, compressed: bool) -> Option<LogFile> {
    let metadata = fs::metadata(&path).ok()?;
    let modified = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(LogFile {
        key,
        path,
        size: metadata.len(),
        modified_ms: u64::try_from(modified.as_millis()).unwrap_or(u64::MAX),
        compressed,
    })
}

fn modified_day(file: &LogFile) -> Option<NaiveDate> {
    let modified = DateTime::from_timestamp_millis(i64::try_from(file.modified_ms).ok()?)?;
    Some(modified.with_timezone(&Local).date_naive())
}

/// Codex names sessions `rollout-<date>T<time>-<id>.jsonl`, compresses old ones
/// to `.jsonl.zst`, and may move them to another folder. The name identifies
/// the session through all of that.
fn codex_log_files(roots: &[PathBuf], since: NaiveDate) -> Vec<LogFile> {
    let mut files: HashMap<u64, LogFile> = HashMap::new();
    for root in roots {
        walk_files(root, MAX_WALK_DEPTH, &mut |path| {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                return;
            };
            let (plain_name, compressed) = match name.strip_suffix(".zst") {
                Some(name) => (name, true),
                None => (name, false),
            };
            let Some(session) = plain_name
                .strip_prefix("rollout-")
                .and_then(|name| name.strip_suffix(".jsonl"))
            else {
                return;
            };
            // A session started just before the window can reach into it.
            let started_recently = session
                .get(..10)
                .and_then(|date| date.parse::<NaiveDate>().ok())
                .is_some_and(|date| date >= days_before(since, 1));
            let key = stable_hash(&[session.as_bytes()]);
            let Some(file) = log_file(path, key, compressed) else {
                return;
            };
            if !started_recently && modified_day(&file).is_none_or(|day| day < since) {
                return;
            }
            let is_better = files.get(&key).is_none_or(|known| {
                (!file.compressed, file.size) > (!known.compressed, known.size)
            });
            if is_better {
                files.insert(key, file);
            }
        });
    }
    files.into_values().collect()
}

/// Claude Code names sessions by id only, so the modification time decides
/// whether a file can hold usage from the window.
fn claude_log_files(roots: &[PathBuf], since: NaiveDate) -> Vec<LogFile> {
    let mut files = Vec::new();
    for root in roots {
        walk_files(root, MAX_WALK_DEPTH, &mut |path| {
            if path
                .extension()
                .is_none_or(|extension| extension != "jsonl")
            {
                return;
            }
            let key = stable_hash(&[path.as_os_str().as_encoded_bytes()]);
            if let Some(file) = log_file(path, key, false) {
                if modified_day(&file).is_some_and(|day| day >= since) {
                    files.push(file);
                }
            }
        });
    }
    files
}

// ---------------------------------------------------------------------------
// Reading log files
// ---------------------------------------------------------------------------

enum Job {
    Codex(CodexFile),
    Claude(Cursor),
}

enum JobResult {
    Codex {
        state: CodexFile,
        finished: bool,
    },
    Claude {
        cursor: Cursor,
        usage: ClaudeUsage,
        finished: bool,
    },
}

impl Job {
    fn run(self, file: &LogFile, since: NaiveDate, deadline: Instant) -> JobResult {
        match self {
            Job::Codex(mut state) => {
                let CodexFile {
                    cursor,
                    parser,
                    usage,
                } = &mut state;
                let finished = read_log(file, cursor, deadline, |block, _| {
                    for line in lines(block) {
                        if let Some(request) = parser.parse_line(line) {
                            if request.day >= since {
                                add_codex_request(usage, request);
                            }
                        }
                    }
                });
                JobResult::Codex { state, finished }
            }
            Job::Claude(mut cursor) => {
                let mut usage = ClaudeUsage::default();
                let finished = read_log(file, &mut cursor, deadline, |block, offset| {
                    usage.parse_block(file.key, block, offset);
                });
                JobResult::Claude {
                    cursor,
                    usage,
                    finished,
                }
            }
        }
    }
}

/// Feeds everything after `cursor` to `consume` in blocks of whole lines, with
/// each block's position in the file. Returns whether the end was reached.
fn read_log(
    file: &LogFile,
    cursor: &mut Cursor,
    deadline: Instant,
    mut consume: impl FnMut(&[u8], u64),
) -> bool {
    let mut offset = cursor.offset;
    let mut stopped = false;
    let result = open_log(file, offset).and_then(|reader| {
        // An interrupted compressed file would have to be decompressed from
        // its start again, so those are always read in one go.
        let may_stop = !file.compressed;
        read_line_blocks(reader, file.compressed, |block| {
            consume(block, offset);
            offset += block.len() as u64;
            if may_stop && block.ends_with(b"\n") && Instant::now() >= deadline {
                stopped = true;
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        })
    });
    cursor.offset = offset;
    cursor.compressed = file.compressed;
    if stopped {
        cursor.size = 0;
        cursor.modified_ms = 0;
        return false;
    }
    // A file that cannot be read is not retried until it changes.
    if let Err(error) = result {
        eprintln!("lilimit could not read a session log: {error}");
    }
    cursor.size = file.size;
    cursor.modified_ms = file.modified_ms;
    true
}

fn open_log(file: &LogFile, offset: u64) -> io::Result<Box<dyn Read>> {
    let mut source = fs::File::open(&file.path)?;
    if !file.compressed {
        source.seek(SeekFrom::Start(offset))?;
        return Ok(Box::new(source));
    }
    let mut decoder = ruzstd::decoding::StreamingDecoder::new(io::BufReader::new(source))
        .map_err(io::Error::other)?;
    // The plain file may have been read up to here before it was compressed.
    io::copy(&mut decoder.by_ref().take(offset), &mut io::sink())?;
    Ok(Box::new(decoder))
}

/// Calls `consume` with blocks that end at a line break. A last line without
/// one is still being written and is left for the next pass, unless
/// `take_last_line` says the file is final.
fn read_line_blocks(
    mut reader: impl Read,
    take_last_line: bool,
    mut consume: impl FnMut(&[u8]) -> ControlFlow<()>,
) -> io::Result<()> {
    let mut buffer = vec![0_u8; READ_BLOCK_BYTES];
    let mut filled = 0;
    loop {
        if filled == buffer.len() {
            if buffer.len() < MAX_LINE_BYTES {
                buffer.resize(buffer.len() * 2, 0);
            } else {
                // Not a usage record. Its pieces are not valid JSON, so the
                // parsers ignore them.
                if consume(&buffer).is_break() {
                    return Ok(());
                }
                filled = 0;
            }
        }
        let read = match reader.read(&mut buffer[filled..]) {
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if read == 0 {
            if take_last_line && filled > 0 {
                let _ = consume(&buffer[..filled]);
            }
            return Ok(());
        }
        let fresh = filled;
        filled += read;
        let Some(line_break) = memrchr(b'\n', &buffer[fresh..filled]) else {
            continue;
        };
        let end = fresh + line_break + 1;
        if consume(&buffer[..end]).is_break() {
            return Ok(());
        }
        buffer.copy_within(end..filled, 0);
        filled -= end;
    }
}

fn lines(block: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut start = 0;
    memchr_iter(b'\n', block)
        .chain((!block.ends_with(b"\n")).then_some(block.len()))
        .map(move |end| {
            let line = &block[start..end];
            start = end + 1;
            line
        })
}

fn local_day(timestamp: &str) -> Option<NaiveDate> {
    let timestamp = DateTime::parse_from_rfc3339(timestamp).ok()?;
    Some(timestamp.with_timezone(&Local).date_naive())
}

/// Token counts are integers, but some writers emit them as floats.
fn token_count<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    let number = Option::<serde_json::Number>::deserialize(deserializer)?;
    Ok(number.map_or(0, |number| number_tokens(&number)))
}

fn number_tokens(number: &serde_json::Number) -> i64 {
    number
        .as_i64()
        .or_else(|| number.as_f64().map(|value| value.round() as i64))
        .unwrap_or_default()
        .max(0)
}

// ---------------------------------------------------------------------------
// Claude Code
// ---------------------------------------------------------------------------

#[derive(Default)]
struct ClaudeUsage {
    models: Vec<String>,
    messages: Vec<(u64, NaiveDate, ClaudeMessage)>,
}

#[derive(Deserialize)]
struct ClaudeLine<'a> {
    #[serde(rename = "type", borrow, default)]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(rename = "requestId", borrow, default)]
    request_id: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    message: Option<ClaudeLineMessage<'a>>,
}

#[derive(Deserialize)]
struct ClaudeLineMessage<'a> {
    #[serde(borrow, default)]
    id: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    model: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    usage: Option<ClaudeLineUsage<'a>>,
}

#[derive(Deserialize)]
struct ClaudeLineUsage<'a> {
    #[serde(default, deserialize_with = "token_count")]
    input_tokens: i64,
    #[serde(default, deserialize_with = "token_count")]
    cache_read_input_tokens: i64,
    #[serde(default, deserialize_with = "token_count")]
    cache_creation_input_tokens: i64,
    #[serde(default)]
    cache_creation: Option<ClaudeCacheCreation>,
    #[serde(default, deserialize_with = "token_count")]
    output_tokens: i64,
    #[serde(borrow, default)]
    speed: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct ClaudeCacheCreation {
    #[serde(default, deserialize_with = "token_count")]
    ephemeral_1h_input_tokens: i64,
}

impl ClaudeUsage {
    /// Jumps between the few lines that mention usage instead of looking at
    /// every line; transcripts are mostly tool output.
    fn parse_block(&mut self, file_key: u64, block: &[u8], offset: u64) {
        static USAGE: OnceLock<memmem::Finder<'static>> = OnceLock::new();
        let usage = USAGE.get_or_init(|| memmem::Finder::new(b"\"usage\""));
        let mut position = 0;
        while let Some(found) = usage.find(&block[position..]) {
            let found = position + found;
            let start = memrchr(b'\n', &block[position..found])
                .map_or(position, |line_break| position + line_break + 1);
            let end =
                memchr(b'\n', &block[found..]).map_or(block.len(), |line_break| found + line_break);
            self.parse_line(file_key, &block[start..end], offset + start as u64);
            position = end;
        }
    }

    fn parse_line(&mut self, file_key: u64, line: &[u8], offset: u64) {
        if memmem::find(line, b"\"assistant\"").is_none() {
            return;
        }
        let Ok(line) = serde_json::from_slice::<ClaudeLine>(line) else {
            return;
        };
        if line.kind.as_deref() != Some("assistant") {
            return;
        }
        let Some(message) = line.message else {
            return;
        };
        let (Some(usage), Some(model), Some(day)) = (
            message.usage,
            message.model,
            line.timestamp.as_deref().and_then(local_day),
        ) else {
            return;
        };

        let cache_write = usage.cache_creation_input_tokens;
        let cache_write_1h = usage
            .cache_creation
            .map_or(0, |creation| creation.ephemeral_1h_input_tokens)
            .min(cache_write);
        let count = |tokens: i64| u32::try_from(tokens).unwrap_or(u32::MAX);
        let mut counts = ClaudeMessage {
            model: 0,
            fast: usage.speed.as_deref() == Some("fast"),
            input: count(usage.input_tokens),
            cache_read: count(usage.cache_read_input_tokens),
            cache_write_5m: count(cache_write - cache_write_1h),
            cache_write_1h: count(cache_write_1h),
            output: count(usage.output_tokens),
        };
        let model = normalize_claude_model(&model);
        if model.is_empty() || counts.tokens().total() == 0 {
            return;
        }
        let index = self
            .models
            .iter()
            .position(|known| *known == model)
            .unwrap_or_else(|| {
                self.models.push(model);
                self.models.len() - 1
            });
        counts.model = u16::try_from(index).unwrap_or(u16::MAX);

        let key = match (message.id, line.request_id) {
            (Some(id), request) => stable_hash(&[
                id.as_bytes(),
                request.as_deref().unwrap_or_default().as_bytes(),
            ]),
            // Without an id the position in the file identifies the line.
            (None, _) => stable_hash(&[&file_key.to_le_bytes(), &offset.to_le_bytes()]),
        };
        self.messages.push((key, day, counts));
    }
}

// ---------------------------------------------------------------------------
// Codex
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
struct CodexTotals {
    input: i64,
    cached: i64,
    cache_write: i64,
    output: i64,
}

impl CodexTotals {
    fn covers(self, previous: Self) -> bool {
        self.input >= previous.input
            && self.cached >= previous.cached
            && self.output >= previous.output
    }

    fn since(self, previous: Self) -> Self {
        if !self.covers(previous) {
            return self;
        }
        Self {
            input: self.input - previous.input,
            cached: self.cached - previous.cached,
            cache_write: (self.cache_write - previous.cache_write).max(0),
            output: self.output - previous.output,
        }
    }

    fn at_most(self, limit: Self) -> Self {
        Self {
            input: self.input.min(limit.input),
            cached: self.cached.min(limit.cached),
            cache_write: self.cache_write.min(limit.cache_write),
            output: self.output.min(limit.output),
        }
    }

    fn plus(self, other: Self) -> Self {
        Self {
            input: self.input.saturating_add(other.input),
            cached: self.cached.saturating_add(other.cached),
            cache_write: self.cache_write.saturating_add(other.cache_write),
            output: self.output.saturating_add(other.output),
        }
    }

    fn weight(self) -> i64 {
        self.input
            .saturating_add(self.cached)
            .saturating_add(self.output)
    }

    /// Codex sometimes logs an older cumulative total again. It is a repeat
    /// when it is almost as large as the newest one, and a real restart of the
    /// counter otherwise.
    fn is_stale_repeat(self, previous: Self, last: Self) -> bool {
        if self.covers(previous) {
            return false;
        }
        let (current, previous, last) = (self.weight(), previous.weight(), last.weight());
        previous > 0
            && current > 0
            && last > 0
            && (current.saturating_mul(100) >= previous.saturating_mul(98)
                || current.saturating_add(last.saturating_mul(2)) >= previous)
    }
}

/// What has to be remembered between lines, and between passes, of a session.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct CodexParser {
    model: String,
    totals: Option<CodexTotals>,
    last_timestamp: Option<String>,
    /// Set in forked sessions: counts up to this time repeat the parent.
    replay_until_ms: Option<i64>,
    seen_meta: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct CodexRequest {
    day: NaiveDate,
    model: String,
    tokens: CodexTotals,
}

#[derive(Deserialize)]
struct CodexLine<'a> {
    #[serde(rename = "type", borrow, default)]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    payload: Option<CodexPayload<'a>>,
}

#[derive(Deserialize)]
struct CodexPayload<'a> {
    #[serde(rename = "type", borrow, default)]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    model: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    info: Option<CodexInfo<'a>>,
    #[serde(default)]
    parent_thread_id: Option<IgnoredAny>,
    #[serde(default)]
    forked_from_id: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct CodexInfo<'a> {
    #[serde(borrow, default)]
    model: Option<Cow<'a, str>>,
    #[serde(default)]
    total_token_usage: Option<CodexLineTotals>,
    #[serde(default)]
    last_token_usage: Option<CodexLineTotals>,
}

#[derive(Deserialize)]
struct CodexLineTotals {
    #[serde(default, deserialize_with = "token_count")]
    input_tokens: i64,
    #[serde(default, deserialize_with = "token_count")]
    cached_input_tokens: i64,
    #[serde(default, deserialize_with = "token_count")]
    cache_read_input_tokens: i64,
    #[serde(default, deserialize_with = "token_count")]
    cache_write_input_tokens: i64,
    #[serde(default, deserialize_with = "token_count")]
    output_tokens: i64,
}

impl From<CodexLineTotals> for CodexTotals {
    fn from(totals: CodexLineTotals) -> Self {
        Self {
            input: totals.input_tokens,
            cached: totals
                .cached_input_tokens
                .max(totals.cache_read_input_tokens),
            cache_write: totals.cache_write_input_tokens,
            output: totals.output_tokens,
        }
    }
}

impl CodexParser {
    fn parse_line(&mut self, line: &[u8]) -> Option<CodexRequest> {
        // Most lines are model input and output. They say so near the start.
        let head = &line[..line.len().min(200)];
        if memmem::find(head, b"\"type\":\"response_item\"").is_some() {
            return None;
        }
        let mentions = |needle: &[u8]| memmem::find(line, needle).is_some();
        if !(mentions(b"\"token_count\"")
            || mentions(b"\"turn_context\"")
            || mentions(b"\"session_meta\"")
            || mentions(b"\"usage\""))
        {
            return None;
        }

        let record = serde_json::from_slice::<CodexLine>(line).ok()?;
        let Some(kind) = record.kind.as_deref() else {
            return self.parse_bare_usage(&serde_json::from_slice(line).ok()?);
        };
        let payload = record.payload?;
        match kind {
            "session_meta" => {
                self.read_session_meta(&payload, record.timestamp.as_deref());
                None
            }
            "turn_context" => {
                if let Some(model) = payload.model.filter(|model| !model.trim().is_empty()) {
                    self.model = normalize_codex_model(&model);
                }
                None
            }
            _ if payload.kind.as_deref() == Some("token_count") => {
                self.read_token_count(record.timestamp.as_deref()?, payload.info?)
            }
            _ => None,
        }
    }

    fn read_session_meta(&mut self, payload: &CodexPayload, timestamp: Option<&str>) {
        // A forked log can also contain its parent's metadata further down.
        if std::mem::replace(&mut self.seen_meta, true) {
            return;
        }
        if payload.parent_thread_id.is_none() && payload.forked_from_id.is_none() {
            return;
        }
        self.replay_until_ms = [timestamp, payload.timestamp.as_deref()]
            .into_iter()
            .flatten()
            .filter_map(|timestamp| DateTime::parse_from_rfc3339(timestamp).ok())
            .map(|started| started.timestamp_millis() + FORK_REPLAY_MS)
            .max();
    }

    fn read_token_count(&mut self, timestamp: &str, info: CodexInfo) -> Option<CodexRequest> {
        let time = DateTime::parse_from_rfc3339(timestamp).ok()?;
        if self.model.is_empty() {
            if let Some(model) = info.model.filter(|model| !model.trim().is_empty()) {
                self.model = normalize_codex_model(&model);
            }
        }
        let total = info.total_token_usage.map(CodexTotals::from);
        let last = info.last_token_usage.map(CodexTotals::from);
        if self
            .replay_until_ms
            .is_some_and(|until| time.timestamp_millis() <= until)
        {
            self.totals = total.or(self.totals);
            return None;
        }

        let tokens = match (total, self.totals, last) {
            (Some(total), Some(previous), _) if total == previous => return None,
            (Some(total), Some(previous), Some(last)) if total.is_stale_repeat(previous, last) => {
                return None;
            }
            (Some(total), Some(previous), Some(last)) if total.covers(previous) => {
                total.since(previous).at_most(last)
            }
            (Some(total), Some(previous), None) => total.since(previous),
            (Some(_), _, Some(last)) => last,
            (Some(total), None, None) => total,
            (None, _, last) => last?,
        };
        self.totals = Some(match total {
            Some(total) => total,
            None => self.totals.unwrap_or_default().plus(tokens),
        });
        if self.model.is_empty() || tokens.input.saturating_add(tokens.output) <= 0 {
            return None;
        }
        self.last_timestamp = Some(timestamp.to_string());
        Some(CodexRequest {
            day: time.with_timezone(&Local).date_naive(),
            model: self.model.clone(),
            tokens,
        })
    }

    /// `codex exec --json` output stored as a session: API responses without
    /// an envelope, and often without a timestamp.
    fn parse_bare_usage(&mut self, value: &Value) -> Option<CodexRequest> {
        let usage = value.get("usage").or_else(|| {
            ["data", "result", "response"]
                .iter()
                .find_map(|key| value.get(key)?.get("usage"))
        })?;
        let tokens_at = |keys: &[&str]| {
            keys.iter().find_map(|key| match usage.get(key)? {
                Value::Number(number) => Some(number_tokens(number)),
                _ => None,
            })
        };
        let cached = tokens_at(&[
            "cached_input_tokens",
            "cache_read_input_tokens",
            "cached_tokens",
        ])
        .unwrap_or_default();
        let tokens = CodexTotals {
            input: tokens_at(&["input_tokens", "prompt_tokens", "input"])?.max(cached),
            cached,
            cache_write: tokens_at(&["cache_write_input_tokens"]).unwrap_or_default(),
            output: tokens_at(&["output_tokens", "completion_tokens", "output"])?,
        };
        if tokens.input.saturating_add(tokens.output) <= 0 {
            return None;
        }
        let model = [Some(value), value.get("data")]
            .into_iter()
            .flatten()
            .flat_map(|value| [value.get("model"), value.get("model_name")])
            .find_map(|model| model?.as_str())
            .map(normalize_codex_model)
            .filter(|model| !model.is_empty())
            .unwrap_or_else(|| "unknown".to_string());
        let timestamp = value
            .get("timestamp")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .or_else(|| self.last_timestamp.clone())?;
        let day = local_day(&timestamp)?;
        self.last_timestamp = Some(timestamp);
        Some(CodexRequest { day, model, tokens })
    }
}

fn add_codex_request(usage: &mut Vec<CodexBucket>, request: CodexRequest) {
    let long_context = request.tokens.input > CODEX_LONG_CONTEXT_TOKENS;
    let index = usage
        .iter()
        .rposition(|bucket| {
            bucket.day == request.day
                && bucket.model == request.model
                && bucket.long_context == long_context
        })
        .unwrap_or_else(|| {
            usage.push(CodexBucket {
                day: request.day,
                model: request.model,
                long_context,
                input: 0,
                cached: 0,
                cache_write: 0,
                output: 0,
            });
            usage.len() - 1
        });
    let bucket = &mut usage[index];
    bucket.input = bucket.input.saturating_add(request.tokens.input);
    bucket.cached = bucket.cached.saturating_add(request.tokens.cached);
    bucket.cache_write = bucket
        .cache_write
        .saturating_add(request.tokens.cache_write);
    bucket.output = bucket.output.saturating_add(request.tokens.output);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU32, Ordering};

    const NOON: &str = "2026-12-20T12:00:00.000Z";
    const TODAY: &str = "2026-12-20";
    const NO_LIMIT: Duration = Duration::from_secs(60);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static COUNTER: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "lilimit-history-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn roots(&self) -> HistoryRoots {
            HistoryRoots {
                codex: vec![self.0.join("sessions"), self.0.join("archived_sessions")],
                claude: vec![self.0.join("projects")],
            }
        }

        fn write(&self, path: &str, contents: impl AsRef<[u8]>) {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }

        fn append(&self, path: &str, contents: &str) {
            use std::io::Write;
            let mut file = fs::OpenOptions::new()
                .append(true)
                .open(self.0.join(path))
                .unwrap();
            file.write_all(contents.as_bytes()).unwrap();
        }

        fn store(&self) -> HistoryStore {
            HistoryStore::load(self.0.join("cache"))
        }

        fn scan(&self, store: &mut HistoryStore) {
            assert!(store.scan(&self.roots(), today(), 2, NO_LIMIT).complete);
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn today() -> NaiveDate {
        TODAY.parse().unwrap()
    }

    /// `[input, cache read, cache write, 1h share of the write, output]`
    fn claude_line(id: &str, model: &str, tokens: [i64; 5]) -> String {
        let line = json!({
            "type": "assistant",
            "timestamp": NOON,
            "requestId": format!("req_{id}"),
            "message": {
                "id": format!("msg_{id}"),
                "model": model,
                "role": "assistant",
                "usage": {
                    "input_tokens": tokens[0],
                    "cache_read_input_tokens": tokens[1],
                    "cache_creation_input_tokens": tokens[2],
                    "cache_creation": {
                        "ephemeral_1h_input_tokens": tokens[3],
                        "ephemeral_5m_input_tokens": tokens[2] - tokens[3],
                    },
                    "output_tokens": tokens[4],
                    "speed": "standard",
                },
            },
        });
        format!("{line}\n")
    }

    fn codex_meta(started: &str, parent: Option<&str>) -> String {
        let line = json!({
            "timestamp": started,
            "type": "session_meta",
            "payload": { "id": "child", "timestamp": started, "parent_thread_id": parent },
        });
        format!("{line}\n")
    }

    fn codex_model(model: &str) -> String {
        let line = json!({
            "timestamp": NOON,
            "type": "turn_context",
            "payload": { "model": model },
        });
        format!("{line}\n")
    }

    /// Both arguments are `[input, cached, output]`.
    fn codex_count(timestamp: &str, total: [i64; 3], last: [i64; 3]) -> String {
        let usage = |tokens: [i64; 3]| {
            json!({
                "input_tokens": tokens[0],
                "cached_input_tokens": tokens[1],
                "output_tokens": tokens[2],
            })
        };
        let line = json!({
            "timestamp": timestamp,
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "info": { "total_token_usage": usage(total), "last_token_usage": usage(last) },
            },
        });
        format!("{line}\n")
    }

    fn codex_tokens(store: &HistoryStore) -> i64 {
        store
            .codex_summary(today())
            .map_or(0, |summary| summary.month.tokens)
    }

    fn claude_tokens(store: &HistoryStore) -> i64 {
        store
            .claude_summary(today())
            .map_or(0, |summary| summary.month.tokens)
    }

    const SESSION: &str = "sessions/2026/12/20/rollout-2026-12-20T10-00-00-aaaa.jsonl";

    #[test]
    fn counts_each_claude_message_once_with_its_final_usage() {
        let dir = TestDir::new();
        // The same message while streaming, when finished, and again in a fork.
        let finished = claude_line("a", "claude-opus-5-6", [100, 1000, 500, 500, 300]);
        dir.write(
            "projects/one/session.jsonl",
            [
                claude_line("a", "claude-opus-5-6", [100, 1000, 500, 500, 5]),
                finished.clone(),
                claude_line("b", "claude-opus-5-6", [10, 0, 0, 0, 40]),
            ]
            .concat(),
        );
        dir.write(
            "projects/one/session/subagents/fork.jsonl",
            [
                finished,
                claude_line("c", "claude-haiku-4-5", [0, 0, 0, 0, 25]),
            ]
            .concat(),
        );

        let mut store = dir.store();
        dir.scan(&mut store);
        let summary = store.claude_summary(today()).unwrap();
        assert_eq!(summary.today.tokens, 1900 + 50 + 25);
        assert_eq!(summary.month, summary.today);
        assert_eq!(summary.progress, 1.0);
        assert_eq!(summary.today.models[0].model, "claude-opus-5-6");
        let expected = (110.0 * 4.0 + 1000.0 * 0.2 + 500.0 * 8.0 + 340.0 * 20.0) / 1e6;
        let cost = summary.today.models[0].cost_usd.unwrap();
        assert!((cost - expected).abs() < 1e-12, "{cost} != {expected}");
    }

    #[test]
    fn ignores_lines_that_only_look_like_claude_usage() {
        let dir = TestDir::new();
        let quoted = claude_line("quoted", "claude-opus-5-6", [1, 1, 1, 1, 1]);
        dir.write(
            "projects/one/session.jsonl",
            [
                format!(
                    "{}\n",
                    json!({ "type": "user", "message": { "content": quoted } })
                ),
                format!(
                    "{}\n",
                    json!({
                        "type": "user",
                        "timestamp": NOON,
                        "toolUseResult": { "usage": { "output_tokens": 7 }, "kind": "assistant" },
                    })
                ),
                "{\"usage\" \"assistant\" broken\n".to_string(),
                claude_line("synthetic", "<synthetic>", [0, 0, 0, 0, 0]),
                claude_line("real", "claude-novel-9", [2, 0, 0, 0, 3]),
            ]
            .concat(),
        );
        let mut store = dir.store();
        dir.scan(&mut store);
        let month = store.claude_summary(today()).unwrap().month;
        assert_eq!(month.tokens, 5);
        assert_eq!(month.unpriced_tokens, 5);
        assert_eq!(month.models[0].cost_usd, None);
    }

    #[test]
    fn reads_only_what_was_appended_and_waits_for_whole_lines() {
        let dir = TestDir::new();
        let path = "projects/one/session.jsonl";
        let second = claude_line("b", "claude-opus-5-6", [0, 0, 0, 0, 20]);
        let (start, rest) = second.split_at(60);
        dir.write(
            path,
            claude_line("a", "claude-opus-5-6", [0, 0, 0, 0, 10]) + start,
        );
        let mut store = dir.store();
        dir.scan(&mut store);
        assert_eq!(claude_tokens(&store), 10);

        dir.append(path, rest);
        dir.scan(&mut store);
        assert_eq!(claude_tokens(&store), 30);
    }

    #[test]
    fn restores_counts_and_cursors_from_the_cache() {
        let dir = TestDir::new();
        dir.write(
            "projects/one/session.jsonl",
            claude_line("a", "claude-opus-5-6", [1, 2, 3, 1, 4]),
        );
        dir.write(
            SESSION,
            [
                codex_model("gpt-6.3-astra"),
                codex_count(NOON, [100, 50, 10], [100, 50, 10]),
            ]
            .concat(),
        );
        let mut store = dir.store();
        dir.scan(&mut store);
        store.save().unwrap();

        let mut restored = dir.store();
        assert_eq!(
            restored.claude_summary(today()).unwrap().month,
            store.claude_summary(today()).unwrap().month
        );
        assert_eq!(restored.codex, store.codex);
        assert_eq!(restored.claude_files, store.claude_files);
        dir.append(SESSION, &codex_count(NOON, [150, 60, 20], [50, 10, 10]));
        dir.scan(&mut restored);
        assert_eq!(codex_tokens(&restored), 170);
        assert_eq!(claude_tokens(&restored), 10);

        // The cache must not reveal what the sessions were about.
        for entry in fs::read_dir(dir.0.join("cache")).unwrap() {
            let contents = fs::read_to_string(entry.unwrap().path()).unwrap();
            assert!(!contents.contains("projects") && !contents.contains("msg_a"));
        }
    }

    #[test]
    fn rereads_claude_logs_when_a_cached_day_is_missing() {
        let dir = TestDir::new();
        dir.write(
            "projects/one/session.jsonl",
            claude_line("a", "claude-opus-5-6", [0, 0, 0, 0, 4]),
        );
        let mut store = dir.store();
        dir.scan(&mut store);
        store.save().unwrap();
        let day = *store.claude_days.keys().next().unwrap();
        fs::remove_file(store.claude_day_path(day)).unwrap();

        let mut restored = dir.store();
        assert!(restored.claude_files.is_empty());
        dir.scan(&mut restored);
        assert_eq!(claude_tokens(&restored), 4);
    }

    #[test]
    fn follows_a_codex_session_into_the_compressed_archive() {
        let dir = TestDir::new();
        let first = [
            codex_model("gpt-6.3-astra"),
            codex_count(NOON, [100, 50, 10], [100, 50, 10]),
        ]
        .concat();
        dir.write(SESSION, &first);
        let mut store = dir.store();
        dir.scan(&mut store);
        assert_eq!(codex_tokens(&store), 110);

        let whole = first + &codex_count(NOON, [130, 60, 15], [30, 10, 5]);
        fs::remove_file(dir.0.join(SESSION)).unwrap();
        dir.write(
            "archived_sessions/rollout-2026-12-20T10-00-00-aaaa.jsonl.zst",
            ruzstd::encoding::compress_to_vec(
                whole.as_bytes(),
                ruzstd::encoding::CompressionLevel::Fastest,
            ),
        );
        dir.scan(&mut store);
        assert_eq!(codex_tokens(&store), 145);

        // The same total when only the compressed file was ever seen.
        let mut fresh = dir.store();
        dir.scan(&mut fresh);
        assert_eq!(codex_tokens(&fresh), 145);
        assert_eq!(fresh.codex_progress, 1.0);

        // Deleting a session does not undo its usage.
        fs::remove_dir_all(dir.0.join("archived_sessions")).unwrap();
        dir.scan(&mut fresh);
        assert_eq!(codex_tokens(&fresh), 145);
    }

    #[test]
    fn does_not_count_the_parent_usage_a_forked_session_repeats() {
        let dir = TestDir::new();
        dir.write(
            SESSION,
            [
                codex_meta("2026-12-20T12:00:00.000Z", Some("parent")),
                codex_model("gpt-6.3-astra"),
                codex_count("2026-12-20T12:00:00.040Z", [900, 800, 90], [100, 90, 9]),
                codex_count("2026-12-20T12:00:09.000Z", [1000, 890, 100], [100, 90, 10]),
            ]
            .concat(),
        );
        let mut store = dir.store();
        dir.scan(&mut store);
        assert_eq!(codex_tokens(&store), 110);
    }

    #[test]
    fn separates_long_context_requests() {
        let dir = TestDir::new();
        dir.write(
            SESSION,
            [
                codex_meta("2026-12-20T12:00:00.000Z", None),
                codex_model("gpt-6.3-astra"),
                codex_count(NOON, [272_000, 0, 0], [272_000, 0, 0]),
                codex_count(NOON, [572_000, 0, 1_000], [300_000, 0, 1_000]),
            ]
            .concat(),
        );
        let mut store = dir.store();
        dir.scan(&mut store);
        let cost = store.codex_summary(today()).unwrap().month.cost_usd;
        let expected = 0.272 * 8.0 + 0.3 * 16.0 + 0.001 * 60.0;
        assert!((cost - expected).abs() < 1e-9, "{cost} != {expected}");
    }

    #[test]
    fn stops_at_the_budget_and_continues_later() {
        let dir = TestDir::new();
        for index in 0..4 {
            dir.write(
                &format!("projects/one/{index}.jsonl"),
                claude_line(&index.to_string(), "claude-opus-5-6", [0, 0, 0, 0, 10]),
            );
        }
        let mut store = dir.store();
        let mut scan = || {
            let progress = store.scan(&dir.roots(), today(), 1, Duration::ZERO);
            (progress.complete, claude_tokens(&store))
        };
        assert_eq!(scan(), (false, 10));
        // Even without any time left, each pass reads a block of a file or
        // finds its end, so two passes per file are enough.
        let passes = (2..=8).find(|_| scan().0);
        assert!(passes.is_some());
        assert_eq!(claude_tokens(&store), 40);
    }

    #[test]
    fn drops_usage_that_left_the_window() {
        let dir = TestDir::new();
        dir.write(
            "projects/one/session.jsonl",
            claude_line("a", "claude-opus-5-6", [0, 0, 0, 0, 10]),
        );
        let mut store = dir.store();
        dir.scan(&mut store);
        store.save().unwrap();
        let later = today() + Days::new(HISTORY_DAYS);
        assert!(store.claude_summary(later).is_none());
        store.scan(&dir.roots(), later, 1, NO_LIMIT);
        assert!(store.claude_days.is_empty());
    }

    #[test]
    fn codex_parser_handles_cache_aliases_stale_totals_and_bare_usage() {
        let mut parser = CodexParser::default();
        assert!(parser
            .parse_line(codex_model("openai/gpt-5.6").as_bytes())
            .is_none());
        let count = |input: i64, output: i64, cache_read: i64| {
            json!({
                "type": "event_msg",
                "timestamp": NOON,
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": {
                            "input_tokens": input,
                            "cache_read_input_tokens": cache_read,
                            "output_tokens": output,
                        },
                        "last_token_usage": {
                            "input_tokens": 5,
                            "cache_read_input_tokens": cache_read,
                            "output_tokens": 1,
                        },
                    },
                },
            })
            .to_string()
        };
        let mut tokens = |line: String| {
            parser
                .parse_line(line.as_bytes())
                .map(|request| (request.model, request.tokens.input + request.tokens.output))
        };
        let sol = |tokens| Some(("gpt-5.6-sol".to_string(), tokens));
        assert_eq!(tokens(count(10, 3, 2)), sol(6));
        assert_eq!(tokens(count(10, 3, 2)), None);
        assert_eq!(tokens(count(8, 2, 1)), None);
        assert_eq!(tokens(count(15, 5, 2)), sol(6));

        let bare = json!({
            "result": {
                "usage": { "prompt_tokens": 120, "completion_tokens": 30, "cached_tokens": 20 },
            },
            "model": "openai/gpt-5.6-terra",
        });
        assert_eq!(
            tokens(bare.to_string()),
            Some(("gpt-5.6-terra".to_string(), 150))
        );
    }

    #[test]
    fn splits_blocks_at_line_breaks() {
        let long_line = "x".repeat(READ_BLOCK_BYTES * 2 + 10);
        let input = format!("one\n{long_line}\nlast");
        let collect = |take_last_line| {
            let mut seen = Vec::new();
            read_line_blocks(input.as_bytes(), take_last_line, |block| {
                seen.extend(lines(block).map(<[u8]>::len));
                ControlFlow::Continue(())
            })
            .unwrap();
            seen
        };
        assert_eq!(collect(false), [3, long_line.len()]);
        assert_eq!(collect(true), [3, long_line.len(), 4]);
    }

    /// Reads the real logs of this machine, to check speed and totals:
    /// `cargo test --release -- --ignored --nocapture scans_this_machine`
    #[test]
    #[ignore = "depends on the logs of this machine"]
    fn scans_this_machine() {
        let dir = TestDir::new();
        let mut store = dir.store();
        let today = Local::now().date_naive();
        let started = Instant::now();
        loop {
            let progress = store.scan(&crate::history_roots(), today, 4, Duration::from_secs(3));
            println!(
                "{:>6.1?}  Codex {:.3}  Claude {:.3}",
                started.elapsed(),
                store.codex_progress,
                store.claude_progress
            );
            if progress.complete {
                break;
            }
        }
        store.save().unwrap();
        let started = Instant::now();
        let mut restored = dir.store();
        println!("loaded the cache in {:.1?}", started.elapsed());
        let started = Instant::now();
        restored.scan(&crate::history_roots(), today, 4, NO_LIMIT);
        println!("scanned again in {:.1?}", started.elapsed());
        for entry in fs::read_dir(dir.0.join("cache")).unwrap().flatten() {
            println!(
                "{:?}: {} bytes",
                entry.file_name(),
                entry.metadata().unwrap().len()
            );
        }
        println!("{:#?}", store.codex_summary(today));
        println!("{:#?}", store.claude_summary(today));
    }
}
