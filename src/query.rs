use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use rayon::prelude::*;

use crate::filters::View;
use crate::process;
use crate::readers;
use crate::storage::UploadStore;

/// Maximum number of parsed records kept for a single dataset.
pub const MAX_RECORDS_PER_FILE: usize = 1_500_000;
/// Bounded in-memory dataset cache.
pub const MAX_CACHE_ENTRIES: usize = 4;
pub const MAX_CACHED_RECORDS: usize = 2_000_000;
pub const CACHE_TTL: Duration = Duration::from_secs(300);
/// Response pagination bounds.
pub const DEFAULT_LIMIT: usize = 100;
pub const MAX_LIMIT: usize = 200;
/// Strict bounds for the typed `userJson` parameter.
pub const MAX_USER_JSON_BYTES: usize = 16 * 1024;
pub const MAX_USER_JSON_VALUES: usize = 512;

struct CacheSlot {
    data: Option<Arc<CachedDataSet>>,
    loaded_at: Instant,
    loading: bool,
    epoch: u64,
    last_result: Option<Result<Arc<CachedDataSet>, QueryError>>,
}

impl Default for CacheSlot {
    fn default() -> Self {
        CacheSlot {
            data: None,
            loaded_at: Instant::now(),
            loading: false,
            epoch: 0,
            last_result: None,
        }
    }
}

#[derive(Default)]
struct CacheInner {
    map: HashMap<String, CacheSlot>,
}

struct CacheState {
    inner: Mutex<CacheInner>,
    cv: Condvar,
}

struct CachedDataSet {
    records: Vec<crate::Record>,
    iso_dates: Vec<Option<String>>,
    has_non_triggers: bool,
    users: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryError {
    NotFound,
    TooLarge,
    BadRequest,
    Failed,
}

#[derive(Clone)]
pub struct AppState {
    pub default_file: Option<String>,
    cache: Arc<CacheState>,
    pub uploads: Arc<UploadStore>,
}

impl AppState {
    pub fn new(default_file: Option<String>) -> Self {
        Self {
            default_file,
            cache: Arc::new(CacheState {
                inner: Mutex::new(CacheInner::default()),
                cv: Condvar::new(),
            }),
            uploads: Arc::new(UploadStore::new()),
        }
    }

    /// Expire uploads and cached datasets. Called periodically by the server.
    pub fn cleanup_expired(&self) {
        let removed = self.uploads.cleanup_expired();
        let mut guard = lock_cache(&self.cache);
        for id in removed {
            guard.map.remove(&format!("u:{id}"));
        }
        let now = Instant::now();
        let expired: Vec<String> = guard
            .map
            .iter()
            .filter(|(_, slot)| {
                !slot.loading
                    && slot
                        .data
                        .as_ref()
                        .map(|_| now.duration_since(slot.loaded_at) > CACHE_TTL)
                        .unwrap_or(true)
            })
            .map(|(k, _)| k.clone())
            .collect();
        for key in expired {
            guard.map.remove(&key);
        }
        // Drop any cache entry whose upload no longer exists (for example a
        // loader that finished just as the TTL cleanup removed the file).
        let upload_keys: Vec<(String, String)> = guard
            .map
            .iter()
            .filter(|(_, slot)| !slot.loading)
            .filter_map(|(k, _)| k.strip_prefix("u:").map(|id| (k.clone(), id.to_owned())))
            .collect();
        for (key, id) in upload_keys {
            if !self.uploads.is_active(&id) {
                guard.map.remove(&key);
            }
        }
    }

    fn invalidate_cache_key(&self, key: &str) {
        let mut guard = lock_cache(&self.cache);
        if let Some(slot) = guard.map.get_mut(key) {
            if slot.loading {
                slot.data = None;
                slot.last_result = Some(Err(QueryError::NotFound));
            } else {
                guard.map.remove(key);
            }
        }
    }
}

#[derive(serde_derive::Serialize)]
pub struct QueryResponse {
    pub r: Vec<serde_json::Value>,
    pub t: usize,
    pub active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub u: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ut: Option<usize>,
}

impl QueryResponse {
    fn inactive(users: bool) -> QueryResponse {
        if users {
            QueryResponse {
                r: Vec::new(),
                t: 0,
                active: false,
                u: Some(Vec::new()),
                ut: Some(0),
            }
        } else {
            QueryResponse {
                r: Vec::new(),
                t: 0,
                active: false,
                u: None,
                ut: None,
            }
        }
    }
}

pub fn set_exe_dir_as_cwd() {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let _ = std::env::set_current_dir(dir);
        }
    }
}

pub fn log_message(msg: &str) {
    eprintln!("{msg}");
}

#[derive(Clone)]
enum Source {
    Upload(String),
    DefaultPath(String),
}

impl Source {
    fn cache_key(&self) -> String {
        match self {
            Source::Upload(id) => format!("u:{id}"),
            Source::DefaultPath(path) => format!("d:{path}"),
        }
    }
}

fn resolve_source(state: &AppState, params: &HashMap<String, String>) -> Option<Source> {
    match params.get("file").map(String::as_str) {
        Some(id) if !id.is_empty() => {
            if state.uploads.is_active(id) {
                Some(Source::Upload(id.to_owned()))
            } else {
                state.invalidate_cache_key(&format!("u:{id}"));
                None
            }
        }
        _ => state
            .default_file
            .as_ref()
            .filter(|p| !p.is_empty())
            .map(|p| Source::DefaultPath(p.clone())),
    }
}

fn parse_limit(params: &HashMap<String, String>) -> usize {
    params
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(DEFAULT_LIMIT)
        .min(MAX_LIMIT)
}

fn parse_skip(params: &HashMap<String, String>) -> usize {
    params
        .get("skip")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0)
}

pub fn query_records(
    state: &AppState,
    params: &HashMap<String, String>,
) -> Result<QueryResponse, QueryError> {
    let skip = parse_skip(params);
    let limit = parse_limit(params);
    let users_only = params
        .get("users")
        .map(|v| v.as_str() == "true")
        .unwrap_or(false);
    let refresh = params
        .get("refresh")
        .map(|v| v.as_str() == "true")
        .unwrap_or(false);

    let source = match resolve_source(state, params) {
        Some(s) => s,
        None => return Ok(QueryResponse::inactive(users_only)),
    };
    let key = source.cache_key();

    let data = match cached_records(state, &key, &source, refresh) {
        Ok(data) => data,
        Err(QueryError::NotFound) => {
            state.invalidate_cache_key(&key);
            return Ok(QueryResponse::inactive(users_only));
        }
        Err(e) => return Err(e),
    };

    if users_only {
        let total = data.users.len();
        let page: Vec<String> = data.users.iter().skip(skip).take(limit).cloned().collect();
        return Ok(QueryResponse {
            r: Vec::new(),
            t: 0,
            active: true,
            u: Some(page),
            ut: Some(total),
        });
    }

    let filters = build_filters(state, params, data.has_non_triggers)?;
    let all_records = &data.records;
    let iso_dates = &data.iso_dates;

    if !filters.has_any_filter() {
        // No filters at all — fast path, no index vector.
        let total = all_records.len();
        let out_records: Vec<serde_json::Value> = all_records
            .iter()
            .skip(skip)
            .take(limit)
            .map(record_to_json)
            .collect();
        return Ok(QueryResponse {
            r: out_records,
            t: total,
            active: true,
            u: None,
            ut: None,
        });
    }

    if filters.only_trigger_filter() {
        let mut total = 0usize;
        let mut out_records = Vec::new();
        for rec in all_records.iter() {
            let comp = rec.get("component").unwrap_or("");
            if is_trigger_component(comp) {
                continue;
            }
            if total >= skip && out_records.len() < limit {
                out_records.push(record_to_json(rec));
            }
            total += 1;
        }
        return Ok(QueryResponse {
            r: out_records,
            t: total,
            active: true,
            u: None,
            ut: None,
        });
    }

    let matching: Vec<usize> = all_records
        .par_iter()
        .enumerate()
        .filter(|(i, rec)| filters.matches(rec, iso_dates.get(*i).and_then(|d| d.as_deref())))
        .map(|(i, _)| i)
        .collect();

    let total = matching.len();
    let out_records: Vec<serde_json::Value> = matching
        .iter()
        .skip(skip)
        .take(limit)
        .map(|&i| record_to_json(&all_records[i]))
        .collect();

    Ok(QueryResponse {
        r: out_records,
        t: total,
        active: true,
        u: None,
        ut: None,
    })
}

enum UserFilter {
    Csv(Vec<String>),
    Json(Vec<String>),
}

impl UserFilter {
    fn is_empty(&self) -> bool {
        match self {
            UserFilter::Csv(v) | UserFilter::Json(v) => v.is_empty(),
        }
    }

    fn matches(&self, user: &str) -> bool {
        match self {
            UserFilter::Csv(filters) => {
                if filters.is_empty() {
                    true
                } else {
                    filters.iter().any(|f| {
                        f.len() == user.len() && f.as_bytes().eq_ignore_ascii_case(user.as_bytes())
                    })
                }
            }
            UserFilter::Json(values) => {
                if values.is_empty() {
                    true
                } else {
                    // Exact string match, OR semantics.
                    values.iter().any(|v| v == user)
                }
            }
        }
    }
}

struct QueryFilters {
    level_lc: String,
    comp_lc: String,
    proc_lc: String,
    thread_lc: String,
    msg_lc: String,
    source_lc: String,
    line_lc: String,
    source_c_lc: String,
    line_c_lc: String,
    users: UserFilter,
    show_triggers: bool,
    has_non_triggers: bool,
    date_from: Option<String>,
    date_to: Option<String>,
}

impl QueryFilters {
    fn has_any_filter(&self) -> bool {
        !self.level_lc.is_empty()
            || !self.comp_lc.is_empty()
            || !self.proc_lc.is_empty()
            || !self.thread_lc.is_empty()
            || !self.users.is_empty()
            || !self.msg_lc.is_empty()
            || !self.source_lc.is_empty()
            || !self.line_lc.is_empty()
            || !self.source_c_lc.is_empty()
            || !self.line_c_lc.is_empty()
            || (!self.show_triggers && self.has_non_triggers)
            || self.date_from.is_some()
            || self.date_to.is_some()
    }

    fn only_trigger_filter(&self) -> bool {
        !self.show_triggers
            && self.has_non_triggers
            && self.level_lc.is_empty()
            && self.comp_lc.is_empty()
            && self.proc_lc.is_empty()
            && self.thread_lc.is_empty()
            && self.users.is_empty()
            && self.msg_lc.is_empty()
            && self.source_lc.is_empty()
            && self.line_lc.is_empty()
            && self.source_c_lc.is_empty()
            && self.line_c_lc.is_empty()
            && self.date_from.is_none()
            && self.date_to.is_none()
    }

    fn matches(&self, rec: &crate::Record, iso: Option<&str>) -> bool {
        // Single pass to extract fields (avoids 11 linear searches).
        let mut level = "";
        let mut comp = "";
        let mut proc = "";
        let mut thread = "";
        let mut user = "";
        let mut msg = rec.text.as_str();
        let mut source = "";
        let mut line = "";
        let mut source_c = "";
        let mut line_c = "";
        for (k, v) in &rec.variables {
            let s = v.as_str();
            match k.as_str() {
                "level" => level = s,
                "component" => comp = s,
                "proc" => proc = s,
                "thread" => thread = s,
                "user" => user = s,
                "message" => msg = s,
                "source" => source = s,
                "line" => line = s,
                "sourceC" => source_c = s,
                "lineC" => line_c = s,
                _ => {}
            }
        }

        if !self.level_lc.is_empty() && !contains_ascii_ci(level, &self.level_lc) {
            return false;
        }
        if !self.comp_lc.is_empty() && !contains_ascii_ci(comp, &self.comp_lc) {
            return false;
        }
        if !self.proc_lc.is_empty() && !contains_ascii_ci(proc, &self.proc_lc) {
            return false;
        }
        if !self.thread_lc.is_empty() && !contains_ascii_ci(thread, &self.thread_lc) {
            return false;
        }
        if !self.users.matches(user) {
            return false;
        }
        if !self.msg_lc.is_empty() && !contains_ascii_ci(msg, &self.msg_lc) {
            return false;
        }
        if !self.source_lc.is_empty() && !contains_ascii_ci(source, &self.source_lc) {
            return false;
        }
        if !self.line_lc.is_empty() && !contains_ascii_ci(line, &self.line_lc) {
            return false;
        }
        if !self.source_c_lc.is_empty() && !contains_ascii_ci(source_c, &self.source_c_lc) {
            return false;
        }
        if !self.line_c_lc.is_empty() && !contains_ascii_ci(line_c, &self.line_c_lc) {
            return false;
        }
        if !self.show_triggers && self.has_non_triggers && is_trigger_component(comp) {
            return false;
        }
        if self.date_from.is_some() || self.date_to.is_some() {
            let Some(iso) = iso else {
                // Date filtering never includes undated records.
                return false;
            };
            if let Some(from) = &self.date_from {
                if iso < from.as_str() {
                    return false;
                }
            }
            if let Some(to) = &self.date_to {
                if iso > to.as_str() {
                    return false;
                }
            }
        }
        true
    }
}

fn build_filters(
    _state: &AppState,
    params: &HashMap<String, String>,
    has_non_triggers: bool,
) -> Result<QueryFilters, QueryError> {
    let get = |k: &str| params.get(k).map(String::as_str).unwrap_or("");

    let users = match params.get("userJson") {
        Some(raw) => {
            if raw.len() > MAX_USER_JSON_BYTES {
                return Err(QueryError::BadRequest);
            }
            // Typed deserialization only: Vec<String>, no arbitrary JSON values.
            let values: Vec<String> =
                serde_json::from_str(raw).map_err(|_| QueryError::BadRequest)?;
            if values.len() > MAX_USER_JSON_VALUES {
                return Err(QueryError::BadRequest);
            }
            if values.iter().any(|v| v.len() > 1024) {
                return Err(QueryError::BadRequest);
            }
            UserFilter::Json(values)
        }
        None => UserFilter::Csv(parse_user_filters(get("user"))),
    };

    let raw_date_to = get("dateTo");
    let date_to = if !raw_date_to.is_empty() && !raw_date_to.contains(':') {
        format!("{raw_date_to}T23:59:59")
    } else if !raw_date_to.is_empty() && raw_date_to.len() <= 16 {
        format!("{raw_date_to}:59")
    } else {
        raw_date_to.to_owned()
    };
    let date_from = get("dateFrom");

    Ok(QueryFilters {
        level_lc: get("level").to_ascii_lowercase(),
        comp_lc: get("comp").to_ascii_lowercase(),
        proc_lc: get("proc").to_ascii_lowercase(),
        thread_lc: get("thread").to_ascii_lowercase(),
        msg_lc: get("msg").to_ascii_lowercase(),
        source_lc: get("source").to_ascii_lowercase(),
        line_lc: get("line").to_ascii_lowercase(),
        source_c_lc: get("sourceC").to_ascii_lowercase(),
        line_c_lc: get("lineC").to_ascii_lowercase(),
        users,
        show_triggers: get("showTriggers") == "true",
        has_non_triggers,
        date_from: if date_from.is_empty() {
            None
        } else {
            Some(date_from.to_owned())
        },
        date_to: if date_to.is_empty() {
            None
        } else {
            Some(date_to)
        },
    })
}

/// ASCII case-insensitive substring test without allocating per record.
/// `needle_lower` must already be ASCII-lowercased.
fn contains_ascii_ci(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    let hay = haystack.as_bytes();
    let needle = needle_lower.as_bytes();
    if needle.len() > hay.len() {
        return false;
    }
    for start in 0..=(hay.len() - needle.len()) {
        let mut ok = true;
        for (offset, &nb) in needle.iter().enumerate() {
            if !hay[start + offset].eq_ignore_ascii_case(&nb) {
                ok = false;
                break;
            }
        }
        if ok {
            return true;
        }
    }
    false
}

fn is_trigger_component(comp: &str) -> bool {
    comp.len() >= 7 && comp.as_bytes()[..7].eq_ignore_ascii_case(b"TRIGGER")
}

fn record_to_json(rec: &crate::Record) -> serde_json::Value {
    let mut comp = "";
    let mut msg = rec.text.as_str();
    let mut has_message = false;
    for (k, v) in &rec.variables {
        let s = v.as_str();
        match k.as_str() {
            "component" => comp = s,
            "message" => {
                msg = s;
                has_message = true;
            }
            _ => {}
        }
    }
    let is_trigger = is_trigger_component(comp);
    let op_class = detect_op_class(msg);
    let mut vars = serde_json::Map::with_capacity(rec.variables.len());
    for (k, v) in &rec.variables {
        vars.insert(k.clone(), serde_json::Value::String(v.clone()));
    }
    let mut row = serde_json::json!({
        "v": serde_json::Value::Object(vars),
        "c": rec.color,
        "op": op_class,
        "tr": is_trigger,
    });
    if !has_message {
        row["text"] = serde_json::Value::String(rec.text.clone());
    }
    row
}

fn load_records_for(state: &AppState, source: &Source) -> Result<CachedDataSet, QueryError> {
    let (file, display_name, parent) = match source {
        Source::Upload(id) => {
            let opened = state
                .uploads
                .open_for_query(id)
                .ok_or(QueryError::NotFound)?;
            (opened.file, opened.display_name, None)
        }
        Source::DefaultPath(path) => {
            let file = File::open(path).map_err(|_| QueryError::NotFound)?;
            let p = Path::new(path);
            let name = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_owned();
            let parent = p.parent().map(|d| d.to_path_buf());
            (file, name, parent)
        }
    };
    load_records_from_file(file, &display_name, parent.as_deref())
}

fn load_records_from_file(
    file: File,
    display_name: &str,
    view_parent: Option<&Path>,
) -> Result<CachedDataSet, QueryError> {
    let reader = readers::detect_reader_from_file(file).map_err(|_| QueryError::NotFound)?;
    let view = view_for_name_and_dir(display_name, view_parent);

    let mut parsed: Vec<(crate::Record, Option<String>)> = Vec::new();
    let mut has_non_triggers = false;
    let mut users_set: BTreeSet<String> = BTreeSet::new();

    for record in process(reader, view) {
        let rec = match record {
            Ok(r) => r,
            Err(_) => continue,
        };
        if parsed.len() >= MAX_RECORDS_PER_FILE {
            return Err(QueryError::TooLarge);
        }
        let mut comp = "";
        let mut user = "";
        let mut ts = "";
        let mut ts_found = false;
        for (k, v) in &rec.variables {
            let s = v.as_str();
            match k.as_str() {
                "component" => comp = s,
                "user" => user = s,
                "timestamp" | "time" if !ts_found => {
                    ts = s;
                    ts_found = true;
                }
                _ => {}
            }
        }
        if !has_non_triggers && !is_trigger_component(comp) {
            has_non_triggers = true;
        }
        if !user.is_empty() {
            users_set.insert(user.to_owned());
        }
        let iso = if ts_found && !ts.is_empty() {
            date_str_to_iso(ts)
        } else {
            None
        };
        parsed.push((rec, iso));
    }

    // Newest first by reverse read order. Undated records go at the end in a
    // stable way, preserving the reverse-read order inside both groups.
    parsed.reverse();
    let mut dated: Vec<(crate::Record, Option<String>)> = Vec::with_capacity(parsed.len());
    let mut undated: Vec<(crate::Record, Option<String>)> = Vec::new();
    for pair in parsed {
        if pair.1.is_some() {
            dated.push(pair);
        } else {
            undated.push(pair);
        }
    }
    dated.extend(undated);

    let mut records = Vec::with_capacity(dated.len());
    let mut iso_dates = Vec::with_capacity(dated.len());
    for (rec, iso) in dated {
        records.push(rec);
        iso_dates.push(iso);
    }

    Ok(CachedDataSet {
        records,
        iso_dates,
        has_non_triggers,
        users: users_set.into_iter().collect(),
    })
}

fn lock_cache(cache: &CacheState) -> std::sync::MutexGuard<'_, CacheInner> {
    cache.inner.lock().unwrap_or_else(|e| e.into_inner())
}

fn cached_records(
    state: &AppState,
    key: &str,
    source: &Source,
    refresh: bool,
) -> Result<Arc<CachedDataSet>, QueryError> {
    let mut guard = lock_cache(&state.cache);
    let mut needs_refresh = refresh;
    loop {
        enum Action {
            Return(Result<Arc<CachedDataSet>, QueryError>),
            Wait(u64),
            Load,
        }
        let action = {
            let slot = guard.map.entry(key.to_owned()).or_default();
            if slot.loading {
                Action::Wait(slot.epoch)
            } else if !needs_refresh {
                match &slot.data {
                    Some(data) if slot.loaded_at.elapsed() <= CACHE_TTL => {
                        Action::Return(Ok(Arc::clone(data)))
                    }
                    Some(_) => {
                        slot.data = None;
                        Action::Load
                    }
                    None => Action::Load,
                }
            } else {
                // Invalidate the previous version, but share the reload with
                // any concurrent requests instead of starting duplicates.
                slot.data = None;
                Action::Load
            }
        };

        match action {
            Action::Return(res) => return res,
            Action::Wait(epoch) => {
                loop {
                    let still_loading = match guard.map.get(key) {
                        Some(slot) => slot.loading && slot.epoch == epoch,
                        None => false,
                    };
                    if !still_loading {
                        break;
                    }
                    guard = state
                        .cache
                        .cv
                        .wait(guard)
                        .unwrap_or_else(|e| e.into_inner());
                }
                if let Some(slot) = guard.map.get(key) {
                    if let Some(res) = &slot.last_result {
                        return res.clone();
                    }
                }
                needs_refresh = false;
            }
            Action::Load => {
                if let Some(slot) = guard.map.get_mut(key) {
                    slot.loading = true;
                }
                drop(guard);

                let result = load_records_for(state, source).map(Arc::new);

                let mut guard = lock_cache(&state.cache);
                let slot = guard.map.entry(key.to_owned()).or_default();
                slot.loading = false;
                slot.epoch = slot.epoch.wrapping_add(1);
                match &result {
                    Ok(data) => {
                        slot.data = Some(Arc::clone(data));
                        slot.loaded_at = Instant::now();
                        slot.last_result = Some(Ok(Arc::clone(data)));
                    }
                    Err(e) => {
                        slot.data = None;
                        slot.last_result = Some(Err(*e));
                    }
                }
                evict_cache_locked(&mut guard, key);
                state.cache.cv.notify_all();
                return result;
            }
        }
    }
}

fn evict_cache_locked(guard: &mut CacheInner, keep_key: &str) {
    let total_records: usize = guard
        .map
        .values()
        .filter_map(|slot| slot.data.as_ref())
        .map(|d| d.records.len())
        .sum();
    let mut total = total_records;
    while guard.map.len() > MAX_CACHE_ENTRIES || total > MAX_CACHED_RECORDS {
        let candidate = guard
            .map
            .iter()
            .filter(|(k, slot)| k.as_str() != keep_key && !slot.loading && slot.data.is_some())
            .min_by_key(|(_, slot)| slot.loaded_at)
            .map(|(k, _)| k.clone());
        let Some(candidate) = candidate else {
            break;
        };
        if let Some(slot) = guard.map.get(&candidate) {
            if let Some(data) = &slot.data {
                total = total.saturating_sub(data.records.len());
            }
        }
        guard.map.remove(&candidate);
    }
}

pub fn view_for_file(path: &str) -> View {
    let p = Path::new(path);
    let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
    view_for_name_and_dir(fname, p.parent())
}

fn view_for_name_and_dir(fname: &str, parent: Option<&Path>) -> View {
    let lower = fname.to_ascii_lowercase();
    let view_file = if lower.contains("reu") {
        "view_reu.json"
    } else if lower.ends_with(".out") {
        "view_core.json"
    } else {
        ""
    };
    if view_file.is_empty() {
        return View { operations: vec![] };
    }
    if let Some(parent) = parent {
        let view_path = parent.join(view_file);
        if let Ok(file) = File::open(&view_path) {
            if let Ok(v) = serde_json::from_reader(file) {
                return v;
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let exe_dir = exe.parent().unwrap_or(Path::new("."));
        let view_path = exe_dir.join(view_file);
        if let Ok(file) = File::open(&view_path) {
            if let Ok(v) = serde_json::from_reader(file) {
                return v;
            }
        }
        let view_path = exe_dir.join("../Resources").join(view_file);
        if let Ok(file) = File::open(&view_path) {
            if let Ok(v) = serde_json::from_reader(file) {
                return v;
            }
        }
    }
    if let Ok(file) = File::open(view_file) {
        if let Ok(file) = serde_json::from_reader(file) {
            return file;
        }
    }
    embedded_view(view_file).unwrap_or_else(|| View { operations: vec![] })
}

fn embedded_view(view_file: &str) -> Option<View> {
    const VIEW_CORE: &str = include_str!("../view_core.json");
    const VIEW_REU: &str = include_str!("../view_reu.json");
    let json = match view_file {
        "view_core.json" => VIEW_CORE,
        "view_reu.json" => VIEW_REU,
        _ => return None,
    };
    serde_json::from_str(json).ok()
}

pub fn parse_user_filters(raw: &str) -> Vec<String> {
    if raw.is_empty() {
        return Vec::new();
    }
    raw.split(',')
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(|u| u.to_lowercase())
        .collect()
}

pub fn matches_user_filter(user: &str, filters: &[String]) -> bool {
    if filters.is_empty() {
        return true;
    }
    filters
        .iter()
        .any(|f| f.len() == user.len() && f.as_bytes().eq_ignore_ascii_case(user.as_bytes()))
}

fn detect_op_class(msg: &str) -> &'static str {
    let first = msg
        .trim_start()
        .split(|c: char| c.is_whitespace() || c == '(')
        .next()
        .unwrap_or("");
    if first.len() < 2 {
        return "";
    }
    let b = first.as_bytes();
    match b[0] | 32 {
        b's' if (b.len() == 6 && b[1..].eq_ignore_ascii_case(b"elect"))
            || (b.len() == 4 && b[1..].eq_ignore_ascii_case(b"with")) =>
        {
            "select"
        }
        b'i' if b.len() == 6 && b[1..].eq_ignore_ascii_case(b"nsert") => "insert",
        b'u' if b.len() == 6 && b[1..].eq_ignore_ascii_case(b"pdate") => "update",
        b'd' if (b.len() == 6 && b[1..].eq_ignore_ascii_case(b"elete"))
            || (b.len() == 4 && b[1..].eq_ignore_ascii_case(b"rop"))
            || (b.len() == 8 && b[1..].eq_ignore_ascii_case(b"runcate")) =>
        {
            "delete"
        }
        b'c' if (b.len() == 6 && b[1..].eq_ignore_ascii_case(b"reate"))
            || (b.len() == 5 && b[1..].eq_ignore_ascii_case(b"lter")) =>
        {
            "create"
        }
        b'm' if b.len() == 5 && b[1..].eq_ignore_ascii_case(b"erge") => "merge",
        b'b' if b.len() == 5 && b[1..].eq_ignore_ascii_case(b"egin") => "begin",
        b'e' if (b.len() == 4 && b[1..].eq_ignore_ascii_case(b"xec"))
            || (b.len() == 7 && b[1..].eq_ignore_ascii_case(b"xecute"))
            || (b.len() == 4 && b[1..].eq_ignore_ascii_case(b"all"))
            || (b.len() == 7 && b[1..].eq_ignore_ascii_case(b"eclare")) =>
        {
            "exec"
        }
        b'c' if b.len() == 6 && b[1..].eq_ignore_ascii_case(b"ommit") => "commit",
        _ => "",
    }
}

pub fn date_str_to_iso(s: &str) -> Option<String> {
    let space = s.find(' ').unwrap_or(s.len());
    let date_part = &s[..space];
    let time_part = if space < s.len() {
        let after_space = &s[space + 1..];
        after_space.split(',').next().unwrap_or(after_space)
    } else {
        "00:00:00"
    };
    let mut segs = date_part.split('/');
    let v0 = segs.next()?.parse::<u32>().ok()?;
    let v1 = segs.next()?.parse::<u32>().ok()?;
    let v2 = segs.next()?.parse::<u32>().ok()?;
    if segs.next().is_some() {
        return None;
    }
    let (d, m, y) = if s.contains(',') {
        (v0, v1, v2)
    } else {
        (v2, v1, v0)
    };
    let y = if y < 100 { y + 2000 } else { y };
    Some(format!("{:04}-{:02}-{:02}T{}", y, m, d, time_part))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_str_to_iso_core_format() {
        assert_eq!(
            date_str_to_iso("01/07/26 10:00:00,000"),
            Some("2026-07-01T10:00:00".to_owned())
        );
    }

    #[test]
    fn date_str_to_iso_reu_format() {
        assert_eq!(
            date_str_to_iso("25/07/26 10:00:00"),
            Some("2025-07-26T10:00:00".to_owned())
        );
    }

    #[test]
    fn parse_user_filters_splits_comma_separated_values() {
        assert_eq!(
            parse_user_filters("Alice,Bob"),
            vec!["alice".to_owned(), "bob".to_owned()]
        );
        assert!(parse_user_filters("").is_empty());
    }

    #[test]
    fn matches_user_filter_uses_or_semantics() {
        let filters = vec!["alice".to_owned(), "bob".to_owned()];
        assert!(matches_user_filter("Alice", &filters));
        assert!(matches_user_filter("bob", &filters));
        assert!(!matches_user_filter("carol", &filters));
        assert!(matches_user_filter("anyone", &[]));
    }

    #[test]
    fn embedded_view_loads_core_and_reu() {
        assert!(embedded_view("view_core.json").is_some());
        assert!(embedded_view("view_reu.json").is_some());
        assert!(embedded_view("unknown.json").is_none());
    }
}
