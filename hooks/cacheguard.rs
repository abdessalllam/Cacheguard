use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(unix)]
mod sys_lock {
    use std::fs::File;
    use std::os::unix::io::AsRawFd;

    const LOCK_EX: i32 = 2;
    const LOCK_UN: i32 = 8;

    extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }

    pub fn lock_exclusive(f: &File) -> bool {
        unsafe { flock(f.as_raw_fd(), LOCK_EX) == 0 }
    }

    pub fn unlock(f: &File) {
        unsafe {
            let _ = flock(f.as_raw_fd(), LOCK_UN);
        }
    }
}

#[cfg(windows)]
mod sys_lock {
    use std::ffi::c_void;
    use std::fs::File;
    use std::os::windows::io::AsRawHandle;

    const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x0000_0002;

    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        h_event: *mut c_void,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn LockFileEx(
            h_file: *mut c_void,
            dw_flags: u32,
            dw_reserved: u32,
            n_number_of_bytes_to_lock_low: u32,
            n_number_of_bytes_to_lock_high: u32,
            lp_overlapped: *mut Overlapped,
        ) -> i32;
        fn UnlockFileEx(
            h_file: *mut c_void,
            dw_reserved: u32,
            n_number_of_bytes_to_lock_low: u32,
            n_number_of_bytes_to_lock_high: u32,
            lp_overlapped: *mut Overlapped,
        ) -> i32;
    }

    pub fn lock_exclusive(f: &File) -> bool {
        let mut ov = Overlapped {
            internal: 0,
            internal_high: 0,
            offset: 0,
            offset_high: 0,
            h_event: std::ptr::null_mut(),
        };
        unsafe {
            LockFileEx(
                f.as_raw_handle() as *mut c_void,
                LOCKFILE_EXCLUSIVE_LOCK,
                0,
                1,
                0,
                &mut ov,
            ) != 0
        }
    }

    pub fn unlock(f: &File) {
        let mut ov = Overlapped {
            internal: 0,
            internal_high: 0,
            offset: 0,
            offset_high: 0,
            h_event: std::ptr::null_mut(),
        };
        unsafe {
            let _ = UnlockFileEx(f.as_raw_handle() as *mut c_void, 0, 1, 0, &mut ov);
        }
    }
}

struct FileLock {
    file: Option<File>,
}

impl FileLock {
    fn acquire(state_path: &Path) -> Self {
        if let Some(parent) = state_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let lock_path = state_path.with_extension("lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&lock_path)
            .ok();
        match file {
            Some(ref f) => {
                if !sys_lock::lock_exclusive(f) {
                    eprintln!("cacheguard: file lock acquire failed");
                }
            }
            None => eprintln!("cacheguard: failed to open lock file"),
        }
        Self { file }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        if let Some(ref f) = self.file {
            sys_lock::unlock(f);
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(BTreeMap<String, Json>),
}

impl Json {
    fn as_obj(&self) -> Option<&BTreeMap<String, Json>> {
        match self {
            Json::Obj(m) => Some(m),
            _ => None,
        }
    }
    fn as_arr(&self) -> Option<&Vec<Json>> {
        match self {
            Json::Arr(a) => Some(a),
            _ => None,
        }
    }
    fn get(&self, key: &str) -> Option<&Json> {
        self.as_obj()?.get(key)
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }
    fn as_bool_flex(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            Json::Str(s) => match s.trim().to_ascii_lowercase().as_str() {
                "true" => Some(true),
                "false" => Some(false),
                _ => None,
            },
            _ => None,
        }
    }
    fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Num(n) if n.is_finite() => Some(*n),
            _ => None,
        }
    }
    fn as_f64_flex(&self) -> Option<f64> {
        match self {
            Json::Num(n) if n.is_finite() => Some(*n),
            Json::Str(s) => s.trim().parse::<f64>().ok().filter(|n| n.is_finite()),
            _ => None,
        }
    }
    fn as_i64(&self) -> Option<i64> {
        let n = self.as_f64()?;
        if n.fract() == 0.0 && n >= (i64::MIN as f64) && n <= 9_007_199_254_740_992.0 {
            Some(n as i64)
        } else {
            None
        }
    }
    fn as_i64_flex(&self) -> Option<i64> {
        match self {
            Json::Num(_) => self.as_i64(),
            Json::Str(s) => s.trim().parse::<i64>().ok(),
            _ => None,
        }
    }
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Parser<'a> {
    fn new(s: &'a str) -> Self {
        Self { b: s.as_bytes(), i: 0 }
    }
    fn skip_ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\r' | b'\n') {
            self.i += 1;
        }
    }
    fn parse(&mut self) -> Option<Json> {
        self.skip_ws();
        let v = self.parse_val(0)?;
        self.skip_ws();
        if self.i == self.b.len() { Some(v) } else { None }
    }
    fn parse_val(&mut self, depth: usize) -> Option<Json> {
        if depth > 256 {
            return None;
        }
        self.skip_ws();
        let ch = *self.b.get(self.i)?;
        match ch {
            b'{' => self.parse_obj(depth + 1),
            b'[' => self.parse_arr(depth + 1),
            b'"' => self.parse_str().map(Json::Str),
            b't' => self.consume(b"true").map(|_| Json::Bool(true)),
            b'f' => self.consume(b"false").map(|_| Json::Bool(false)),
            b'n' => self.consume(b"null").map(|_| Json::Null),
            b'-' | b'0'..=b'9' => self.parse_num().map(Json::Num),
            _ => None,
        }
    }
    fn consume(&mut self, lit: &[u8]) -> Option<()> {
        if self.b.get(self.i..self.i + lit.len()) == Some(lit) {
            self.i += lit.len();
            Some(())
        } else {
            None
        }
    }
    fn parse_obj(&mut self, depth: usize) -> Option<Json> {
        self.i += 1;
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.b.get(self.i) == Some(&b'}') {
            self.i += 1;
            return Some(Json::Obj(map));
        }
        loop {
            self.skip_ws();
            if self.b.get(self.i) != Some(&b'"') {
                return None;
            }
            let k = self.parse_str()?;
            self.skip_ws();
            if self.b.get(self.i) != Some(&b':') {
                return None;
            }
            self.i += 1;
            let v = self.parse_val(depth)?;
            map.insert(k, v);
            self.skip_ws();
            match self.b.get(self.i)? {
                b',' => self.i += 1,
                b'}' => {
                    self.i += 1;
                    return Some(Json::Obj(map));
                }
                _ => return None,
            }
        }
    }
    fn parse_arr(&mut self, depth: usize) -> Option<Json> {
        self.i += 1;
        let mut vec = Vec::new();
        self.skip_ws();
        if self.b.get(self.i) == Some(&b']') {
            self.i += 1;
            return Some(Json::Arr(vec));
        }
        loop {
            let v = self.parse_val(depth)?;
            vec.push(v);
            self.skip_ws();
            match self.b.get(self.i)? {
                b',' => self.i += 1,
                b']' => {
                    self.i += 1;
                    return Some(Json::Arr(vec));
                }
                _ => return None,
            }
        }
    }
    fn parse_str(&mut self) -> Option<String> {
        self.i += 1;
        let mut out = String::new();
        while self.i < self.b.len() {
            let ch = self.b[self.i];
            if ch == b'"' {
                self.i += 1;
                return Some(out);
            }
            if ch == b'\\' {
                self.i += 1;
                let esc = *self.b.get(self.i)?;
                self.i += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let cp = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&cp) {
                            let saved = self.i;
                            if self.b.get(self.i..self.i + 2) == Some(b"\\u") {
                                self.i += 2;
                                let low = self.parse_hex4()?;
                                if (0xDC00..=0xDFFF).contains(&low) {
                                    let combined = 0x10000
                                        + (((cp as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                    if let Some(c) = char::from_u32(combined) {
                                        out.push(c);
                                    }
                                    continue;
                                }
                                // Rewind when the second escape is not a low surrogate so it is still decoded.
                                self.i = saved;
                            }
                            out.push('\u{FFFD}');
                        } else if let Some(c) = char::from_u32(cp as u32) {
                            out.push(c);
                        } else {
                            out.push('\u{FFFD}');
                        }
                    }
                    _ => return None,
                }
            } else {
                let start = self.i;
                while self.i < self.b.len() && self.b[self.i] != b'"' && self.b[self.i] != b'\\' {
                    self.i += 1;
                }
                let s = std::str::from_utf8(&self.b[start..self.i]).ok()?;
                out.push_str(s);
            }
        }
        None
    }
    fn parse_hex4(&mut self) -> Option<u16> {
        let slice = self.b.get(self.i..self.i + 4)?;
        if !slice.iter().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        self.i += 4;
        let s = std::str::from_utf8(slice).ok()?;
        u16::from_str_radix(s, 16).ok()
    }
    fn parse_num(&mut self) -> Option<f64> {
        let start = self.i;
        if self.b.get(self.i) == Some(&b'-') {
            self.i += 1;
        }
        while self.i < self.b.len()
            && matches!(self.b[self.i], b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')
        {
            self.i += 1;
        }
        let s = std::str::from_utf8(&self.b[start..self.i]).ok()?;
        s.parse::<f64>().ok().filter(|n| n.is_finite())
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_to_string(v: &Json) -> String {
    match v {
        Json::Null => "null".to_string(),
        Json::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        Json::Num(n) => {
            if n.is_finite() && n.fract() == 0.0 && n.abs() < 9e15 {
                format!("{}", *n as i64)
            } else {
                format!("{}", n)
            }
        }
        Json::Str(s) => json_escape(s),
        Json::Arr(a) => {
            let parts: Vec<String> = a.iter().map(json_to_string).collect();
            format!("[{}]", parts.join(","))
        }
        Json::Obj(m) => {
            let parts: Vec<String> = m
                .iter()
                .map(|(k, val)| format!("{}:{}", json_escape(k), json_to_string(val)))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
    }
}

const HELIUM_MIN_CTX: i64 = 80_000;
const HELIUM_DURATION_S: i64 = 75;
const HELIUM_MIN_DURATION_S: i64 = 45;
const HELIUM_MAX_DURATION_S: i64 = 90;
const WAIT_TTL_S: f64 = 600.0;
const PENDING_ARM_TTL_S: f64 = 15.0;
const STATE_PRUNE_AGE_S: f64 = 7.0 * 86_400.0;

fn helium_max_beats(ctx: i64) -> i64 {
    if ctx < HELIUM_MIN_CTX {
        0
    } else if ctx < 150_000 {
        3
    } else if ctx < 300_000 {
        4
    } else if ctx < 500_000 {
        5
    } else {
        6
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum ModelFamily {
    FlashLite,
    Helium,
    NeonHydrogen,
}

fn classify_model(model: &str) -> Option<ModelFamily> {
    let s = model.to_ascii_lowercase();
    if s.contains("flash-lite") || s.contains("flash_lite") || s.contains("flash lite") {
        Some(ModelFamily::FlashLite)
    } else if s.contains("helium") {
        Some(ModelFamily::Helium)
    } else if s.contains("neon") || s.contains("hydrogen") {
        Some(ModelFamily::NeonHydrogen)
    } else {
        None
    }
}

fn is_keepalive_prompt(prompt: &str) -> bool {
    let low = prompt.to_ascii_lowercase();
    low.contains("[cacheguard")
        || low.contains("cacheguard-keepalive")
        || low.contains("[cache-keepalive")
        || low.contains("cache-keepalive")
}

fn is_subagent_session(payload: &Json) -> bool {
    let cid = payload.get("conversationId").and_then(|v| v.as_str()).unwrap_or("");
    let root_cid = payload.get("rootConversationId").and_then(|v| v.as_str()).unwrap_or("");
    !root_cid.is_empty() && !cid.is_empty() && root_cid != cid
}

fn is_id_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'/' | b'.')
}

fn contains_exact_token(haystack: &str, prefix: &str, id: &str) -> bool {
    if id.is_empty() {
        return false;
    }
    let needle = format!("{}{}", prefix, id);
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    if nb.len() > hb.len() {
        return false;
    }
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(&needle) {
        let pos = start + rel;
        let end = pos + nb.len();
        let before_ok = !prefix.is_empty() || pos == 0 || !is_id_char(hb[pos - 1]);
        let after_ok = end == hb.len() || !is_id_char(hb[end]);
        if before_ok && after_ok {
            return true;
        }
        start = pos + 1;
    }
    false
}

fn extract_task_id(text: &str) -> Option<String> {
    let low = text.to_ascii_lowercase();
    for needle in ["task id:", "task id \""] {
        if let Some(pos) = low.find(needle) {
            let rest = text[pos + needle.len()..].trim_start();
            let raw: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/' | '.'))
                .collect();
            let cleaned = raw.trim_end_matches('.');
            if !cleaned.is_empty() {
                return Some(cleaned.to_string());
            }
        }
    }
    None
}

fn extract_all_json_field_strs(text: &str, key: &str) -> Vec<String> {
    let pat = format!("\"{}\"", key);
    let mut out = Vec::new();
    let mut offset = 0;
    while let Some(rel) = text[offset..].find(&pat) {
        let after_key = offset + rel + pat.len();
        let rest = &text[after_key..];
        if let Some(colon) = rest.find(':') {
            let after_colon = rest[colon + 1..].trim_start();
            if let Some(val_rest) = after_colon.strip_prefix('"') {
                if let Some(end) = val_rest.find('"') {
                    let s = val_rest[..end].trim();
                    if !s.is_empty() && !out.iter().any(|x| x == s) {
                        out.push(s.to_string());
                    }
                }
            }
        }
        offset = after_key;
    }
    out
}

fn parse_message_lines(content: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim_start();
        if !trimmed.starts_with("[Message]") {
            continue;
        }
        let sender = trimmed
            .find("sender=")
            .map(|p| {
                let rest = &trimmed[p + 7..];
                rest.split_whitespace().next().unwrap_or("")
            })
            .unwrap_or("");
        let body = trimmed.find("content=").map(|p| &trimmed[p + 8..]).unwrap_or("");
        out.push((sender, body));
    }
    out
}

struct SysMsg {
    step: i64,
    content: String,
}

struct TranscriptTail {
    model: String,
    ctx: i64,
    last_user_step: i64,
    sys_msgs: Vec<SysMsg>,
    step_statuses: BTreeMap<i64, String>,
}

fn read_transcript_tail(path: &str, fallback_model: &str, min_step: i64) -> TranscriptTail {
    let mut res = TranscriptTail {
        model: fallback_model.to_string(),
        ctx: 0,
        last_user_step: -1,
        sys_msgs: Vec::new(),
        step_statuses: BTreeMap::new(),
    };
    if path.is_empty() {
        return res;
    }
    let mut fh = match File::open(path) {
        Ok(f) => f,
        Err(_) => return res,
    };
    let len = fh.metadata().map(|m| m.len()).unwrap_or(0);
    if len == 0 {
        return res;
    }

    let windows: [u64; 4] = [131_072, 524_288, 2_097_152, 8_388_608];
    let mut buf = Vec::new();
    for &win in &windows {
        let start = len.saturating_sub(win);
        buf.clear();
        if fh.seek(SeekFrom::Start(start)).is_err() || fh.read_to_end(&mut buf).is_err() {
            return res;
        }
        let text = String::from_utf8_lossy(&buf);
        let mut lines_iter = text.lines();
        if start > 0 {
            let _ = lines_iter.next();
        }
        let mut got_planner = false;
        let mut earliest_seen: i64 = i64::MAX;
        res.model = fallback_model.to_string();
        res.ctx = 0;
        res.last_user_step = -1;
        res.sys_msgs.clear();
        res.step_statuses.clear();

        let lines_vec: Vec<&str> = lines_iter.collect();
        for line in lines_vec.iter().rev() {
            let maybe_pr = !got_planner && line.contains("\"PLANNER_RESPONSE\"");
            let maybe_sm = line.contains("\"SYSTEM_MESSAGE\"");
            let maybe_ui = res.last_user_step < 0 && line.contains("\"USER_INPUT\"");
            let maybe_gen = min_step >= 0 && line.contains("\"GENERIC\"");
            if !maybe_pr && !maybe_sm && !maybe_ui && !maybe_gen {
                continue;
            }
            let obj = match Parser::new(line).parse() {
                Some(v) => v,
                None => continue,
            };
            let tp = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let si = obj.get("step_index").and_then(|v| v.as_i64_flex()).unwrap_or(-1);
            if si >= 0 && si < earliest_seen {
                earliest_seen = si;
            }
            if maybe_pr && tp == "PLANNER_RESPONSE" {
                let it = obj.get("input_tokens").and_then(|v| v.as_i64_flex()).unwrap_or(0);
                let cr = obj.get("cache_read_tokens").and_then(|v| v.as_i64_flex()).unwrap_or(0);
                let m = obj.get("model").and_then(|v| v.as_str()).unwrap_or("");
                if !m.is_empty() || it > 0 || cr > 0 {
                    if !m.is_empty() {
                        res.model = m.to_string();
                    }
                    res.ctx = it.saturating_add(cr);
                    got_planner = true;
                }
            } else if maybe_sm && tp == "SYSTEM_MESSAGE" && si >= 0 {
                let content = obj.get("content").and_then(|v| v.as_str()).unwrap_or("").to_string();
                res.sys_msgs.push(SysMsg { step: si, content });
            } else if maybe_ui && tp == "USER_INPUT" && si >= 0 {
                res.last_user_step = si;
            } else if maybe_gen && tp == "GENERIC" && si >= min_step {
                if let Some(st_str) = obj.get("status").and_then(|v| v.as_str()) {
                    res.step_statuses.entry(si).or_insert_with(|| st_str.to_string());
                }
            }
        }
        res.sys_msgs.reverse();
        let covered_min = min_step < 0 || start == 0 || earliest_seen <= min_step;
        if (got_planner && covered_min) || start == 0 {
            break;
        }
    }
    res
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[derive(Clone, Debug)]
struct WaitEntry {
    kind: String,
    step: i64,
    started_at: f64,
    ref_id: String,
}

struct State {
    armed_at: f64,
    armed_step: i64,
    armed_duration_s: i64,
    armed_task_id: String,
    armed_condition: String,
    pending_arm_at: f64,
    beats_fired: i64,
    arms_in_wait: i64,
    wait_start_step: i64,
    last_counted_beat_step: i64,
    next_seq: i64,
    pending_waits: BTreeMap<String, WaitEntry>,
}

impl State {
    fn new_empty() -> Self {
        Self {
            armed_at: 0.0,
            armed_step: -1,
            armed_duration_s: 0,
            armed_task_id: String::new(),
            armed_condition: String::new(),
            pending_arm_at: 0.0,
            beats_fired: 0,
            arms_in_wait: 0,
            wait_start_step: -1,
            last_counted_beat_step: -1,
            next_seq: 0,
            pending_waits: BTreeMap::new(),
        }
    }
    fn clear_armed(&mut self) {
        self.armed_at = 0.0;
        self.armed_step = -1;
        self.armed_duration_s = 0;
        self.armed_task_id.clear();
        self.armed_condition.clear();
        self.pending_arm_at = 0.0;
    }
    fn reset_wait(&mut self) {
        self.clear_armed();
        self.beats_fired = 0;
        self.arms_in_wait = 0;
        self.wait_start_step = -1;
        self.last_counted_beat_step = -1;
        self.pending_waits.clear();
    }
    fn min_tracked_step(&self) -> i64 {
        let mut m: Option<i64> = None;
        for w in self.pending_waits.values() {
            if w.step >= 0 {
                m = Some(m.map_or(w.step, |cur| cur.min(w.step)));
            }
        }
        if self.armed_step >= 0 {
            m = Some(m.map_or(self.armed_step, |cur| cur.min(self.armed_step)));
        }
        if self.wait_start_step >= 0 {
            m = Some(m.map_or(self.wait_start_step, |cur| cur.min(self.wait_start_step)));
        }
        m.unwrap_or(-1)
    }
    fn load(path: &Path) -> Self {
        let raw = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(_) => return Self::new_empty(),
        };
        let obj = match Parser::new(&raw).parse() {
            Some(v) => v,
            None => return Self::new_empty(),
        };
        let mut s = Self::new_empty();
        if let Some(v) = obj.get("armed_at").and_then(|v| v.as_f64()) { s.armed_at = v; }
        if let Some(v) = obj.get("armed_step").and_then(|v| v.as_i64()) { s.armed_step = v; }
        if let Some(v) = obj.get("armed_duration_s").and_then(|v| v.as_i64()) { s.armed_duration_s = v; }
        if let Some(v) = obj.get("armed_task_id").and_then(|v| v.as_str()) { s.armed_task_id = v.to_string(); }
        if let Some(v) = obj.get("armed_condition").and_then(|v| v.as_str()) { s.armed_condition = v.to_string(); }
        if let Some(v) = obj.get("pending_arm_at").and_then(|v| v.as_f64()) { s.pending_arm_at = v; }
        if let Some(v) = obj.get("beats_fired").and_then(|v| v.as_i64()) { s.beats_fired = v; }
        if let Some(v) = obj.get("arms_in_wait").and_then(|v| v.as_i64()) { s.arms_in_wait = v; }
        if let Some(v) = obj.get("wait_start_step").and_then(|v| v.as_i64()) { s.wait_start_step = v; }
        if let Some(v) = obj.get("last_counted_beat_step").and_then(|v| v.as_i64()) { s.last_counted_beat_step = v; }
        if let Some(v) = obj.get("next_seq").and_then(|v| v.as_i64()) { s.next_seq = v; }
        if let Some(map) = obj.get("pending_waits").and_then(|v| v.as_obj()) {
            for (k, val) in map {
                let kind = val.get("kind").and_then(|v| v.as_str()).unwrap_or("cmd").to_string();
                let step = val.get("step").and_then(|v| v.as_i64()).unwrap_or(-1);
                let started_at = val.get("started_at").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let ref_id = val.get("ref_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                s.pending_waits.insert(k.clone(), WaitEntry { kind, step, started_at, ref_id });
            }
        }
        s
    }
    fn save(&self, path: &Path) -> bool {
        if let Some(parent) = path.parent() {
            if fs::create_dir_all(parent).is_err() {
                eprintln!("cacheguard: failed to create state dir");
                return false;
            }
        }
        let mut root = BTreeMap::new();
        root.insert("armed_at".to_string(), Json::Num(self.armed_at));
        root.insert("armed_step".to_string(), Json::Num(self.armed_step as f64));
        root.insert("armed_duration_s".to_string(), Json::Num(self.armed_duration_s as f64));
        root.insert("armed_task_id".to_string(), Json::Str(self.armed_task_id.clone()));
        root.insert("armed_condition".to_string(), Json::Str(self.armed_condition.clone()));
        root.insert("pending_arm_at".to_string(), Json::Num(self.pending_arm_at));
        root.insert("beats_fired".to_string(), Json::Num(self.beats_fired as f64));
        root.insert("arms_in_wait".to_string(), Json::Num(self.arms_in_wait as f64));
        root.insert("wait_start_step".to_string(), Json::Num(self.wait_start_step as f64));
        root.insert("last_counted_beat_step".to_string(), Json::Num(self.last_counted_beat_step as f64));
        root.insert("next_seq".to_string(), Json::Num(self.next_seq as f64));
        let mut pw = BTreeMap::new();
        for (k, w) in &self.pending_waits {
            let mut wm = BTreeMap::new();
            wm.insert("kind".to_string(), Json::Str(w.kind.clone()));
            wm.insert("step".to_string(), Json::Num(w.step as f64));
            wm.insert("started_at".to_string(), Json::Num(w.started_at));
            wm.insert("ref_id".to_string(), Json::Str(w.ref_id.clone()));
            pw.insert(k.clone(), Json::Obj(wm));
        }
        root.insert("pending_waits".to_string(), Json::Obj(pw));
        let data = json_to_string(&Json::Obj(root));
        let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        // Close the temp handle before renaming so Windows MoveFileEx does not hit sharing conflicts.
        let write_ok = match OpenOptions::new().write(true).create(true).truncate(true).open(&tmp) {
            Ok(mut f) => f.write_all(data.as_bytes()).is_ok(),
            Err(_) => {
                eprintln!("cacheguard: failed to open temp state file");
                return false;
            }
        };
        if !write_ok {
            let _ = fs::remove_file(&tmp);
            eprintln!("cacheguard: failed to write temp state file");
            return false;
        }
        if replace_file(&tmp, path) {
            true
        } else {
            let _ = fs::remove_file(&tmp);
            eprintln!("cacheguard: failed to persist state file");
            false
        }
    }
}

fn replace_file(tmp: &Path, dst: &Path) -> bool {
    if fs::rename(tmp, dst).is_ok() {
        return true;
    }
    #[cfg(windows)]
    {
        for _ in 0..3 {
            std::thread::sleep(std::time::Duration::from_millis(5));
            if fs::rename(tmp, dst).is_ok() {
                return true;
            }
        }
    }
    false
}

fn fallback_home() -> PathBuf {
    for var in ["HOME", "USERPROFILE"] {
        if let Ok(h) = env::var(var) {
            if !h.is_empty() {
                return PathBuf::from(h);
            }
        }
    }
    env::temp_dir()
}

fn state_path_for(payload: &Json) -> (PathBuf, bool) {
    let adir = payload.get("artifactDirectoryPath").and_then(|v| v.as_str()).unwrap_or("");
    let cid = payload.get("conversationId").and_then(|v| v.as_str()).unwrap_or("unknown");
    let safe_cid: String = cid
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') { c } else { '_' })
        .collect();
    let fname = format!(".cacheguard_state_{}.json", safe_cid);
    if !adir.is_empty() {
        return (PathBuf::from(adir).join("scratch").join(fname), false);
    }
    if let Ok(pdata) = env::var("PLUGIN_DATA") {
        if !pdata.is_empty() {
            return (PathBuf::from(pdata).join(fname), true);
        }
    }
    let dir = fallback_home()
        .join(".gemini")
        .join("config")
        .join("plugins")
        .join("cacheguard")
        .join(".state");
    (dir.join(fname), true)
}

fn prune_old_state_files(dir: &Path, now: f64) {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for ent in entries.flatten() {
        let name = ent.file_name();
        let name_s = name.to_string_lossy();
        if !name_s.starts_with(".cacheguard_state_") || !name_s.ends_with(".json") {
            continue;
        }
        if let Ok(meta) = ent.metadata() {
            if let Ok(mtime) = meta.modified() {
                if let Ok(dur) = mtime.duration_since(UNIX_EPOCH) {
                    if now - dur.as_secs_f64() > STATE_PRUNE_AGE_S {
                        let _ = fs::remove_file(ent.path());
                    }
                }
            }
        }
    }
}

fn is_fired_keepalive_msg(msg: &SysMsg, armed_task_id: &str) -> bool {
    if msg.content.contains("Stop hook blocked termination:") {
        return false;
    }
    for (sender, body) in parse_message_lines(&msg.content) {
        if !armed_task_id.is_empty() && sender == armed_task_id {
            return true;
        }
        if sender.contains("/task-") && !body.contains("finished with result:") {
            let b = body.trim_start().to_ascii_lowercase();
            if b.starts_with("[cacheguard") || b.starts_with("[cache-keepalive") {
                return true;
            }
        }
    }
    false
}

fn msg_has_exact_sender(msg: &SysMsg, target: &str) -> bool {
    if target.is_empty() {
        return false;
    }
    parse_message_lines(&msg.content).iter().any(|(sender, _)| *sender == target)
}

fn msg_finishes_task(msg: &SysMsg, task_id: &str) -> bool {
    if task_id.is_empty() {
        return false;
    }
    parse_message_lines(&msg.content).iter().any(|(sender, body)| {
        (*sender == task_id || contains_exact_token(body, "", task_id))
            && body.contains("finished with result:")
    })
}

fn reconcile_state(st: &mut State, tail: &TranscriptTail, now: f64) -> bool {
    let mut changed = false;

    if st.pending_arm_at > 0.0 && (now - st.pending_arm_at) > PENDING_ARM_TTL_S {
        st.pending_arm_at = 0.0;
        changed = true;
    }

    let mut drop_keys = Vec::new();
    for (k, w) in &st.pending_waits {
        if w.started_at > 0.0 && (now - w.started_at) > WAIT_TTL_S {
            drop_keys.push(k.clone());
            continue;
        }
        if w.kind == "cmd" {
            if let Some(status) = tail.step_statuses.get(&w.step) {
                if status != "RUNNING" {
                    drop_keys.push(k.clone());
                    continue;
                }
            }
            if !w.ref_id.is_empty()
                && tail.sys_msgs.iter().any(|m| m.step > w.step && msg_finishes_task(m, &w.ref_id))
            {
                drop_keys.push(k.clone());
                continue;
            }
        } else if w.kind == "workflow" {
            if !w.ref_id.is_empty()
                && tail.sys_msgs.iter().any(|m| m.step > w.step && msg_finishes_task(m, &w.ref_id))
            {
                drop_keys.push(k.clone());
                continue;
            }
            if w.ref_id.is_empty() && tail.last_user_step > w.step {
                drop_keys.push(k.clone());
                continue;
            }
        } else {
            // Prune fire-and-forget send_message and swarm waits once a new user turn starts.
            if matches!(w.kind.as_str(), "msg" | "swarm") && tail.last_user_step > w.step {
                drop_keys.push(k.clone());
                continue;
            }
            if !w.ref_id.is_empty() {
                let done = tail.sys_msgs.iter().any(|m| {
                    m.step > w.step
                        && (msg_has_exact_sender(m, &w.ref_id)
                            || msg_finishes_task(m, &w.ref_id)
                            || (w.kind == "swarm"
                                && parse_message_lines(&m.content).iter().any(|(sender, body)| {
                                    *sender == w.ref_id
                                        || contains_exact_token(body, "@", &w.ref_id)
                                        || contains_exact_token(body, "", &w.ref_id)
                                })))
                });
                if done {
                    drop_keys.push(k.clone());
                    continue;
                }
            } else if tail.last_user_step > w.step {
                drop_keys.push(k.clone());
                continue;
            }
        }
    }
    for k in drop_keys {
        st.pending_waits.remove(&k);
        changed = true;
    }

    let min_beat_step = st.wait_start_step.max(st.last_counted_beat_step);
    let armed_tid_snap = st.armed_task_id.clone();
    for m in &tail.sys_msgs {
        if m.step > min_beat_step && is_fired_keepalive_msg(m, &armed_tid_snap) {
            st.beats_fired = st.beats_fired.saturating_add(1);
            st.last_counted_beat_step = m.step;
            if st.armed_at > 0.0 && m.step > st.armed_step {
                st.clear_armed();
            }
            changed = true;
        }
    }

    if st.armed_at > 0.0 {
        let mut disarmed = false;
        if let Some(status) = tail.step_statuses.get(&st.armed_step) {
            if status != "RUNNING" {
                disarmed = true;
            }
        }
        if !disarmed && (now - st.armed_at) >= (st.armed_duration_s.saturating_add(15)) as f64 {
            disarmed = true;
        }
        if !disarmed {
            for m in &tail.sys_msgs {
                if m.step <= st.armed_step {
                    continue;
                }
                let msgs = parse_message_lines(&m.content);
                if msgs.is_empty() {
                    continue;
                }
                if st.armed_condition.eq_ignore_ascii_case("any") {
                    disarmed = true;
                    break;
                } else if !st.armed_condition.is_empty()
                    && msgs.iter().any(|(sender, _)| *sender == st.armed_condition)
                {
                    disarmed = true;
                    break;
                }
            }
        }
        if disarmed {
            st.clear_armed();
            changed = true;
        }
    }

    if st.pending_waits.is_empty()
        && (st.beats_fired != 0 || st.arms_in_wait != 0 || st.wait_start_step != -1)
    {
        st.beats_fired = 0;
        st.arms_in_wait = 0;
        st.wait_start_step = -1;
        st.last_counted_beat_step = -1;
        changed = true;
    }

    changed
}

fn transcript_fired_beats_since(tail: &TranscriptTail, since_step: i64) -> i64 {
    tail.sys_msgs
        .iter()
        .filter(|m| m.step > since_step && is_fired_keepalive_msg(m, ""))
        .count() as i64
}

fn make_decision(decision: &str, reason: Option<&str>) -> Json {
    let mut m = BTreeMap::new();
    m.insert("decision".to_string(), Json::Str(decision.to_string()));
    if let Some(r) = reason {
        m.insert("reason".to_string(), Json::Str(r.to_string()));
    }
    Json::Obj(m)
}

fn insert_wait(st: &mut State, key: String, entry: WaitEntry) {
    if st.pending_waits.is_empty() {
        st.beats_fired = 0;
        st.arms_in_wait = 0;
        st.wait_start_step = entry.step;
        st.last_counted_beat_step = entry.step;
    }
    st.pending_waits.insert(key, entry);
}

fn next_wait_key(st: &mut State, tc_id: &str, prefix: &str, step_idx: i64) -> String {
    if !tc_id.is_empty() {
        return tc_id.to_string();
    }
    st.next_seq = st.next_seq.saturating_add(1);
    format!("{}_{}_{}", prefix, step_idx, st.next_seq)
}

fn handle_pre_tool_use(payload: &Json) -> Json {
    let tc = match payload.get("toolCall") {
        Some(v) => v,
        None => return Json::Obj(BTreeMap::new()),
    };
    let name = tc.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let tc_id = tc.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let args = tc.get("args");
    let step_idx = payload.get("stepIdx").and_then(|v| v.as_i64_flex()).unwrap_or(0);
    let cid = payload.get("conversationId").and_then(|v| v.as_str()).unwrap_or("");
    let is_subagent = is_subagent_session(payload);
    let (spath, _) = state_path_for(payload);

    // Record non-daemon starts here because PostToolUse on run_command fires only after exit.
    if name == "run_command" {
        if is_subagent {
            return Json::Obj(BTreeMap::new());
        }
        let is_daemon = args.and_then(|a| a.get("IsDaemon")).and_then(|v| v.as_bool_flex()).unwrap_or(false);
        if !is_daemon {
            let _lock = FileLock::acquire(&spath);
            let mut st = State::load(&spath);
            let key = next_wait_key(&mut st, tc_id, "cmd", step_idx);
            let ref_id = if cid.is_empty() { String::new() } else { format!("{}/task-{}", cid, step_idx) };
            insert_wait(
                &mut st,
                key,
                WaitEntry { kind: "cmd".to_string(), step: step_idx, started_at: now_secs(), ref_id },
            );
            st.save(&spath);
        }
        return Json::Obj(BTreeMap::new());
    }

    if name == "run_workflow" {
        if is_subagent {
            return Json::Obj(BTreeMap::new());
        }
        let _lock = FileLock::acquire(&spath);
        let mut st = State::load(&spath);
        let key = next_wait_key(&mut st, tc_id, "wf", step_idx);
        let ref_id = if cid.is_empty() { String::new() } else { format!("{}/task-{}", cid, step_idx) };
        insert_wait(
            &mut st,
            key,
            WaitEntry { kind: "workflow".to_string(), step: step_idx, started_at: now_secs(), ref_id },
        );
        st.save(&spath);
        return Json::Obj(BTreeMap::new());
    }

    if name != "schedule" {
        return Json::Obj(BTreeMap::new());
    }

    let args_obj = match args {
        Some(a) if a.as_obj().is_some() => a,
        _ => return Json::Obj(BTreeMap::new()),
    };
    let prompt = args_obj.get("Prompt").and_then(|v| v.as_str()).unwrap_or("");
    if !is_keepalive_prompt(prompt) {
        return Json::Obj(BTreeMap::new());
    }

    if is_subagent {
        return make_decision(
            "deny",
            Some("Cache-keepalive timers are disabled inside subagents; keep workers short and let the root session handle waits."),
        );
    }

    if args_obj.get("IsDaemon").and_then(|v| v.as_bool_flex()) == Some(true) {
        return make_decision(
            "deny",
            Some("Cache-keepalive schedule must set IsDaemon=false so it can never run past the current task."),
        );
    }

    let cron = args_obj.get("CronExpression").and_then(|v| v.as_str()).unwrap_or("");
    if !cron.is_empty() {
        return make_decision(
            "deny",
            Some("Keepalive CronExpression is forbidden (crons do not auto-cancel on task completion). Use one-shot DurationSeconds=75 with TimerCondition='any' on Helium (ctx >= 80k)."),
        );
    }

    let _lock = FileLock::acquire(&spath);
    let mut st = State::load(&spath);
    let tpath = payload.get("transcriptPath").and_then(|v| v.as_str()).unwrap_or("");
    let fallback_m = payload.get("modelName").and_then(|v| v.as_str()).unwrap_or("");
    let tail = read_transcript_tail(tpath, fallback_m, st.min_tracked_step());
    let now = now_secs();
    if reconcile_state(&mut st, &tail, now) {
        st.save(&spath);
    }

    let fam = classify_model(&tail.model);
    match fam {
        Some(ModelFamily::FlashLite) => {
            return make_decision(
                "deny",
                Some("Cache-keepalive timers are forbidden on Flash-Lite ($0.30/1M input; cold miss is cheaper than a heartbeat)."),
            );
        }
        Some(ModelFamily::NeonHydrogen) => {
            return make_decision(
                "deny",
                Some("Cache-keepalive timers are disabled on Neon and Hydrogen (native 10-30m sliding cache TTL; 2-request heartbeats lose money)."),
            );
        }
        None => {
            let msg = format!(
                "Cache-keepalive timers are only allowed on Gemini Helium (ctx >= 80k); current model is '{}'.",
                tail.model
            );
            return make_decision("deny", Some(&msg));
        }
        Some(ModelFamily::Helium) => {}
    }

    let max_beats = helium_max_beats(tail.ctx);
    if max_beats == 0 {
        let msg = format!(
            "Cache-keepalive requires context >= 80k on Helium (current context ~{}k).",
            tail.ctx / 1000
        );
        return make_decision("deny", Some(&msg));
    }

    let dur_v = match args_obj.get("DurationSeconds").and_then(|v| v.as_f64_flex()) {
        Some(v) if v > 0.0 => v,
        _ => {
            return make_decision(
                "deny",
                Some("Keepalive timer requires DurationSeconds=75 and TimerCondition='any' on Helium."),
            );
        }
    };
    if dur_v < HELIUM_MIN_DURATION_S as f64 || dur_v > HELIUM_MAX_DURATION_S as f64 {
        let msg = format!(
            "Keepalive DurationSeconds={} is outside [{}, {}] for helium. Use DurationSeconds={} with TimerCondition='any'.",
            dur_v as i64, HELIUM_MIN_DURATION_S, HELIUM_MAX_DURATION_S, HELIUM_DURATION_S
        );
        return make_decision("deny", Some(&msg));
    }

    let cond = args_obj
        .get("TimerCondition")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if cond.is_empty() || cond.eq_ignore_ascii_case("never") {
        return make_decision(
            "deny",
            Some("Keepalive one-shot timer MUST set TimerCondition='any' (or an active wait sender ID) so it auto-cancels on completion."),
        );
    }

    if st.pending_waits.is_empty() {
        return make_decision(
            "deny",
            Some("Cache-keepalive timer requires an active non-daemon background task, subagent, or workflow; never arm while idle."),
        );
    }

    if !cond.eq_ignore_ascii_case("any")
        && !st.pending_waits.values().any(|w| !w.ref_id.is_empty() && w.ref_id == cond)
    {
        return make_decision(
            "deny",
            Some("Keepalive TimerCondition must be 'any' or match an active wait sender ID so the timer auto-cancels."),
        );
    }

    if st.armed_at > 0.0 || (st.pending_arm_at > 0.0 && (now - st.pending_arm_at) <= PENDING_ARM_TTL_S) {
        return make_decision(
            "deny",
            Some("A cache-keepalive timer is already live or being armed for this wait; do not arm a duplicate."),
        );
    }

    let effective_fired = st.beats_fired.max(transcript_fired_beats_since(&tail, st.wait_start_step));
    if effective_fired >= max_beats || st.arms_in_wait >= max_beats.saturating_add(2) {
        let msg = format!(
            "Keepalive hard cap reached ({} fired beats for ~{}k context). Do not arm another keepalive.",
            max_beats, tail.ctx / 1000
        );
        return make_decision("deny", Some(&msg));
    }

    st.pending_arm_at = now;
    st.save(&spath);

    // Return {} so PreToolUse stays neutral instead of auto-approving calls that would prompt.
    Json::Obj(BTreeMap::new())
}

fn handle_post_tool_use(payload: &Json) -> Json {
    if is_subagent_session(payload) {
        return Json::Obj(BTreeMap::new());
    }
    let tc = match payload.get("toolCall") {
        Some(v) => v,
        None => return Json::Obj(BTreeMap::new()),
    };
    let name = tc.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let tc_id = tc.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let args = tc.get("args");
    let step_idx = payload.get("stepIdx").and_then(|v| v.as_i64_flex()).unwrap_or(0);
    let cid = payload.get("conversationId").and_then(|v| v.as_str()).unwrap_or("");
    let root_cid = payload.get("rootConversationId").and_then(|v| v.as_str()).unwrap_or("");
    let err = payload.get("error").and_then(|v| v.as_str()).unwrap_or("");
    let result = payload.get("result").and_then(|v| v.as_str()).unwrap_or("");
    let (spath, _) = state_path_for(payload);

    if name == "run_command" {
        let _lock = FileLock::acquire(&spath);
        let mut st = State::load(&spath);
        let mut removed = false;
        if !tc_id.is_empty() && st.pending_waits.remove(tc_id).is_some() {
            removed = true;
        } else {
            let match_key = st
                .pending_waits
                .iter()
                .find(|(_, w)| w.kind == "cmd" && w.step == step_idx)
                .map(|(k, _)| k.clone());
            if let Some(k) = match_key {
                st.pending_waits.remove(&k);
                removed = true;
            }
        }
        if removed {
            if st.pending_waits.is_empty() {
                st.beats_fired = 0;
                st.arms_in_wait = 0;
                st.wait_start_step = -1;
                st.last_counted_beat_step = -1;
            }
            st.save(&spath);
        }
        return Json::Obj(BTreeMap::new());
    }

    if name == "run_workflow" {
        let _lock = FileLock::acquire(&spath);
        let mut st = State::load(&spath);
        let rlow = result.to_ascii_lowercase();
        let still_bg = err.is_empty()
            && (rlow.contains("running as a background") || rlow.contains("task id"));
        if still_bg {
            if let Some(tid) = extract_task_id(result) {
                if !tc_id.is_empty() {
                    if let Some(w) = st.pending_waits.get_mut(tc_id) {
                        w.ref_id = tid;
                    }
                } else if let Some(k) = st
                    .pending_waits
                    .iter()
                    .find(|(_, w)| w.kind == "workflow" && w.step == step_idx)
                    .map(|(k, _)| k.clone())
                {
                    if let Some(w) = st.pending_waits.get_mut(&k) {
                        w.ref_id = tid;
                    }
                }
            }
            st.save(&spath);
        } else {
            let mut removed = !tc_id.is_empty() && st.pending_waits.remove(tc_id).is_some();
            if !removed {
                if let Some(k) = st
                    .pending_waits
                    .iter()
                    .find(|(_, w)| w.kind == "workflow" && w.step == step_idx)
                    .map(|(k, _)| k.clone())
                {
                    st.pending_waits.remove(&k);
                    removed = true;
                }
            }
            if removed {
                if st.pending_waits.is_empty() {
                    st.beats_fired = 0;
                    st.arms_in_wait = 0;
                    st.wait_start_step = -1;
                    st.last_counted_beat_step = -1;
                }
                st.save(&spath);
            }
        }
        return Json::Obj(BTreeMap::new());
    }

    if name == "invoke_subagent" && err.is_empty() {
        let _lock = FileLock::acquire(&spath);
        let mut st = State::load(&spath);
        let ids = extract_all_json_field_strs(result, "conversationId");
        let now = now_secs();
        if ids.is_empty() {
            let key = next_wait_key(&mut st, tc_id, "agent", step_idx);
            insert_wait(
                &mut st,
                key,
                WaitEntry { kind: "agent".to_string(), step: step_idx, started_at: now, ref_id: String::new() },
            );
        } else {
            for (idx, sub_id) in ids.into_iter().enumerate() {
                let key = if !tc_id.is_empty() {
                    if idx == 0 { tc_id.to_string() } else { format!("{}_{}", tc_id, idx) }
                } else {
                    next_wait_key(&mut st, "", "agent", step_idx)
                };
                insert_wait(
                    &mut st,
                    key,
                    WaitEntry { kind: "agent".to_string(), step: step_idx, started_at: now, ref_id: sub_id },
                );
            }
        }
        st.save(&spath);
        return Json::Obj(BTreeMap::new());
    }

    if name == "send_message" && err.is_empty() {
        let recipient = args.and_then(|a| a.get("Recipient")).and_then(|v| v.as_str()).unwrap_or("").to_string();
        if !recipient.is_empty() && recipient != cid && recipient != root_cid {
            let _lock = FileLock::acquire(&spath);
            let mut st = State::load(&spath);
            let key = next_wait_key(&mut st, tc_id, "msg", step_idx);
            insert_wait(
                &mut st,
                key,
                WaitEntry { kind: "msg".to_string(), step: step_idx, started_at: now_secs(), ref_id: recipient },
            );
            st.save(&spath);
        }
        return Json::Obj(BTreeMap::new());
    }

    if name == "swarm" && err.is_empty() {
        let action = args.and_then(|a| a.get("action")).and_then(|v| v.as_str()).unwrap_or("");
        let wname = args.and_then(|a| a.get("name")).and_then(|v| v.as_str()).unwrap_or("").to_string();
        if action == "add" {
            let _lock = FileLock::acquire(&spath);
            let mut st = State::load(&spath);
            let ids = extract_all_json_field_strs(result, "conversationId");
            let now = now_secs();
            if ids.is_empty() {
                let key = next_wait_key(&mut st, tc_id, "swarm", step_idx);
                insert_wait(
                    &mut st,
                    key,
                    WaitEntry { kind: "swarm".to_string(), step: step_idx, started_at: now, ref_id: wname },
                );
            } else {
                for (idx, wid) in ids.into_iter().enumerate() {
                    let key = if !tc_id.is_empty() {
                        if idx == 0 { tc_id.to_string() } else { format!("{}_{}", tc_id, idx) }
                    } else {
                        next_wait_key(&mut st, "", "swarm", step_idx)
                    };
                    insert_wait(
                        &mut st,
                        key,
                        WaitEntry { kind: "swarm".to_string(), step: step_idx, started_at: now, ref_id: wid },
                    );
                }
            }
            st.save(&spath);
        } else if action == "kill" && !wname.is_empty() {
            let _lock = FileLock::acquire(&spath);
            let mut st = State::load(&spath);
            let before = st.pending_waits.len();
            st.pending_waits.retain(|_, w| !(w.kind == "swarm" && w.ref_id == wname));
            if st.pending_waits.len() != before {
                st.save(&spath);
            }
        }
        return Json::Obj(BTreeMap::new());
    }

    if name == "schedule" {
        let prompt = args.and_then(|a| a.get("Prompt")).and_then(|v| v.as_str()).unwrap_or("");
        if !is_keepalive_prompt(prompt) {
            return Json::Obj(BTreeMap::new());
        }
        let _lock = FileLock::acquire(&spath);
        let mut st = State::load(&spath);
        st.pending_arm_at = 0.0;
        if !err.is_empty() || result.to_ascii_lowercase().contains("wait cancelled") {
            st.save(&spath);
            return Json::Obj(BTreeMap::new());
        }
        st.armed_at = now_secs();
        st.armed_step = step_idx;
        st.armed_duration_s = args
            .and_then(|a| a.get("DurationSeconds"))
            .and_then(|v| v.as_i64_flex())
            .unwrap_or(HELIUM_DURATION_S);
        st.armed_task_id = extract_task_id(result).unwrap_or_else(|| {
            if cid.is_empty() { String::new() } else { format!("{}/task-{}", cid, step_idx) }
        });
        st.armed_condition = args
            .and_then(|a| a.get("TimerCondition"))
            .and_then(|v| v.as_str())
            .unwrap_or("any")
            .trim()
            .to_string();
        st.arms_in_wait = st.arms_in_wait.saturating_add(1);
        st.save(&spath);
        return Json::Obj(BTreeMap::new());
    }

    if name == "manage_task" && err.is_empty() {
        let action = args.and_then(|a| a.get("Action")).and_then(|v| v.as_str()).unwrap_or("");
        let task_id = args.and_then(|a| a.get("TaskId")).and_then(|v| v.as_str()).unwrap_or("");
        if action == "kill" && !task_id.is_empty() {
            let _lock = FileLock::acquire(&spath);
            let mut st = State::load(&spath);
            let mut changed = false;
            if !st.armed_task_id.is_empty() && st.armed_task_id == task_id {
                st.clear_armed();
                changed = true;
            }
            let before = st.pending_waits.len();
            st.pending_waits.retain(|_, w| w.ref_id != task_id);
            if st.pending_waits.len() != before {
                changed = true;
            }
            if changed {
                st.save(&spath);
            }
        }
        return Json::Obj(BTreeMap::new());
    }

    if name == "manage_subagents" && err.is_empty() {
        let action = args.and_then(|a| a.get("Action")).and_then(|v| v.as_str()).unwrap_or("");
        let _lock = FileLock::acquire(&spath);
        let mut st = State::load(&spath);
        let before = st.pending_waits.len();
        if action == "kill_all" {
            st.pending_waits.retain(|_, w| !matches!(w.kind.as_str(), "agent" | "msg"));
        } else if action == "kill" {
            if let Some(ids) = args.and_then(|a| a.get("ConversationIds")).and_then(|v| v.as_arr()) {
                let kill_set: Vec<&str> = ids.iter().filter_map(|v| v.as_str()).collect();
                st.pending_waits.retain(|_, w| {
                    !(matches!(w.kind.as_str(), "agent" | "msg")
                        && kill_set.iter().any(|id| *id == w.ref_id))
                });
            }
        }
        if st.pending_waits.len() != before {
            st.save(&spath);
        }
        return Json::Obj(BTreeMap::new());
    }

    Json::Obj(BTreeMap::new())
}

fn handle_stop(payload: &Json) -> Json {
    if is_subagent_session(payload) {
        return Json::Obj(BTreeMap::new());
    }

    let (spath, is_fallback_dir) = state_path_for(payload);
    let _lock = FileLock::acquire(&spath);
    let mut st = State::load(&spath);
    let now = now_secs();

    if payload.get("fullyIdle").and_then(|v| v.as_bool_flex()) == Some(true) {
        if st.beats_fired != 0
            || st.arms_in_wait != 0
            || st.armed_at != 0.0
            || st.pending_arm_at != 0.0
            || !st.pending_waits.is_empty()
        {
            st.reset_wait();
            st.save(&spath);
        }
        if is_fallback_dir {
            if let Some(parent) = spath.parent() {
                prune_old_state_files(parent, now);
            }
        }
        return Json::Obj(BTreeMap::new());
    }

    let term = payload.get("terminationReason").and_then(|v| v.as_str()).unwrap_or("");
    if term != "NO_TOOL_CALL" {
        if matches!(term, "USER_CANCELED" | "ERROR") && (st.armed_at > 0.0 || st.pending_arm_at > 0.0) {
            st.clear_armed();
            st.save(&spath);
        }
        return Json::Obj(BTreeMap::new());
    }

    if payload.get("continuationActive").and_then(|v| v.as_bool_flex()) == Some(true) {
        return Json::Obj(BTreeMap::new());
    }

    let tpath = payload.get("transcriptPath").and_then(|v| v.as_str()).unwrap_or("");
    let fallback_m = payload.get("modelName").and_then(|v| v.as_str()).unwrap_or("");
    let tail = read_transcript_tail(tpath, fallback_m, st.min_tracked_step());
    if reconcile_state(&mut st, &tail, now) {
        st.save(&spath);
    }

    if classify_model(&tail.model) != Some(ModelFamily::Helium) {
        return Json::Obj(BTreeMap::new());
    }

    let max_beats = helium_max_beats(tail.ctx);
    if max_beats == 0 || st.pending_waits.is_empty() || st.armed_at > 0.0 {
        return Json::Obj(BTreeMap::new());
    }

    let effective_fired = st.beats_fired.max(transcript_fired_beats_since(&tail, st.wait_start_step));
    if effective_fired >= max_beats || st.arms_in_wait >= max_beats.saturating_add(2) {
        return Json::Obj(BTreeMap::new());
    }

    let next_beat = effective_fired.saturating_add(1);
    let prompt_text = if next_beat < max_beats {
        format!(
            "[cacheguard {}/{}] Background wait still active: call only schedule(DurationSeconds={}, TimerCondition='any') for beat {}/{} with no other tools, then reply keepalive.",
            next_beat,
            max_beats,
            HELIUM_DURATION_S,
            next_beat.saturating_add(1),
            max_beats
        )
    } else {
        format!(
            "[cacheguard {}/{}] Final beat (cap reached): run 0 tools and reply keepalive.",
            max_beats, max_beats
        )
    };
    let reason = format!(
        "CacheGuard keepalive required before waiting on background task ({}, context ~{}k, cap {} beats): call schedule(DurationSeconds={}, TimerCondition='any', Prompt=\"{}\") then end your turn.",
        tail.model,
        tail.ctx / 1000,
        max_beats,
        HELIUM_DURATION_S,
        prompt_text
    );
    make_decision("continue", Some(&reason))
}

fn main() {
    let event_arg = env::args().nth(1).unwrap_or_default();
    let mut raw = String::new();
    if std::io::stdin().read_to_string(&mut raw).is_err() {
        println!("{{}}");
        return;
    }
    let payload = if raw.trim().is_empty() {
        Json::Obj(BTreeMap::new())
    } else {
        match Parser::new(&raw).parse() {
            Some(v) => v,
            None => {
                println!("{{}}");
                return;
            }
        }
    };
    let event = if !event_arg.is_empty() {
        event_arg
    } else {
        payload
            .get("hookEventName")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };

    let out = match event.as_str() {
        "PreToolUse" => handle_pre_tool_use(&payload),
        "PostToolUse" => handle_post_tool_use(&payload),
        "Stop" => handle_stop(&payload),
        _ => Json::Obj(BTreeMap::new()),
    };
    println!("{}", json_to_string(&out));
}
