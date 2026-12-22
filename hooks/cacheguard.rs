use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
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

const MIN_CONTEXT: f64 = 80_000.0;
const MAX_BEATS: i64 = 3;
const TIMER_S: f64 = 75.0;

const PASS: &str = "{}";
const DENY_SHAPE: &str = r#"{"decision":"deny","reason":"CacheGuard: a cache timer must be schedule(DurationSeconds=75, TimerCondition=\"any\", Prompt=\"[cacheguard N/3] keepalive\"), with no cron and no daemon."}"#;
const DENY_SESSION: &str = r#"{"decision":"deny","reason":"CacheGuard: cache timers are only for Gemini Helium root sessions with 80k+ context. Do not retry; carry on without one."}"#;
const DENY_PENDING: &str = r#"{"decision":"deny","reason":"CacheGuard: a cache timer is already pending. Do not set another."}"#;
const DENY_CAP: &str = r#"{"decision":"deny","reason":"CacheGuard: 3 beats is the limit for one command. Do not re-arm; end your turn and wait."}"#;
const DENY_STATE: &str = r#"{"decision":"deny","reason":"CacheGuard: could not record the timer, so it is not allowed. Carry on without one."}"#;

enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr,
    Obj(BTreeMap<String, Json>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(m) => m.get(key),
            _ => None,
        }
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }
    fn as_num(&self) -> Option<f64> {
        match self {
            Json::Num(n) => Some(*n),
            Json::Str(s) => s.trim().parse::<f64>().ok(),
            _ => None,
        }
    }
    fn is_true(&self) -> bool {
        matches!(self, Json::Bool(true)) || self.as_str().is_some_and(|s| s.eq_ignore_ascii_case("true"))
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
        self.skip_ws();
        if self.b.get(self.i) == Some(&b']') {
            self.i += 1;
            return Some(Json::Arr);
        }
        loop {
            self.parse_val(depth)?;
            self.skip_ws();
            match self.b.get(self.i)? {
                b',' => self.i += 1,
                b']' => {
                    self.i += 1;
                    return Some(Json::Arr);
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

fn is_keepalive_prompt(prompt: &str) -> bool {
    let low = prompt.trim().to_lowercase();
    if ["[cacheguard", "[cache-keepalive", "cacheguard-keepalive"]
        .iter()
        .any(|tag| low.starts_with(tag))
    {
        return true;
    }
    // Reminders may mention these words, so an untagged timer matches only if that is all it says.
    let letters: String = low.chars().filter(|c| c.is_alphabetic()).collect();
    matches!(
        letters.as_str(),
        "keepalive"
            | "cachekeepalive"
            | "cacheguardkeepalive"
            | "heartbeat"
            | "cacheheartbeat"
            | "replykeepalive"
            | "keepcachewarm"
    ) || letters.starts_with("keeppromptcachewarm")
        || letters.starts_with("keepthepromptcachewarm")
}

fn is_bounded_timer(prompt: &str, args: &Json) -> bool {
    let low = prompt.trim().to_ascii_lowercase();
    let tagged = (1..=MAX_BEATS).any(|n| low.starts_with(&format!("[cacheguard {}/{}]", n, MAX_BEATS)));
    let any = args
        .get("TimerCondition")
        .and_then(Json::as_str)
        .is_some_and(|c| c.eq_ignore_ascii_case("any"));
    let no_cron = match args.get("CronExpression") {
        None | Some(Json::Null) => true,
        Some(v) => v.as_str() == Some(""),
    };
    tagged
        && any
        && no_cron
        && args.get("DurationSeconds").and_then(Json::as_num) == Some(TIMER_S)
        && !args.get("IsDaemon").is_some_and(Json::is_true)
}

fn newest_model_and_context(path: &str) -> Option<(String, f64)> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let mut buf = Vec::new();
    // Widen until a response is found, because one tool output can exceed the first window.
    for window in [131_072_u64, 524_288, 2_097_152, 8_388_608] {
        let start = len.saturating_sub(window);
        buf.clear();
        file.seek(SeekFrom::Start(start)).ok()?;
        file.read_to_end(&mut buf).ok()?;
        for line in String::from_utf8_lossy(&buf).lines().rev() {
            if !line.contains("\"PLANNER_RESPONSE\"") {
                continue;
            }
            let entry = match Parser::new(line).parse() {
                Some(v) => v,
                None => continue,
            };
            if entry.get("type").and_then(Json::as_str) != Some("PLANNER_RESPONSE") {
                continue;
            }
            let tokens = |key: &str| entry.get(key).and_then(Json::as_num).unwrap_or(0.0);
            let context = tokens("input_tokens") + tokens("cache_read_tokens");
            match entry.get("model").and_then(Json::as_str) {
                Some(model) if !model.is_empty() && context > 0.0 => {
                    return Some((model.to_ascii_lowercase(), context));
                }
                _ => {}
            }
        }
        if start == 0 {
            break;
        }
    }
    None
}

fn state_path(payload: &Json) -> Option<PathBuf> {
    let dir = payload.get("artifactDirectoryPath").and_then(Json::as_str).filter(|d| !d.is_empty())?;
    let cid: String = payload
        .get("conversationId")
        .and_then(Json::as_str)
        .unwrap_or("unknown")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') { c } else { '_' })
        .collect();
    Some(Path::new(dir).join("scratch").join(format!(".cacheguard_state_{}.json", cid)))
}

fn load_timer(path: &Path) -> (f64, f64) {
    let saved = fs::read_to_string(path).ok().and_then(|raw| Parser::new(&raw).parse());
    let field = |key: &str| saved.as_ref().and_then(|s| s.get(key)).and_then(Json::as_num).unwrap_or(0.0);
    (field("armed_at"), field("beats"))
}

fn save_timer(path: &Path, armed_at: f64, beats: f64) -> bool {
    fs::write(path, format!("{{\"armed_at\":{},\"beats\":{}}}", armed_at, beats)).is_ok()
}

fn arm_timer(path: &Path) -> &'static str {
    let _lock = FileLock::acquire(path);
    let (armed_at, beats) = load_timer(path);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    // The timer is one-shot, so refusing another until it has expired rules out two live timers.
    if (now - armed_at).abs() < TIMER_S {
        DENY_PENDING
    } else if beats >= MAX_BEATS as f64 {
        DENY_CAP
    } else if save_timer(path, now, beats + 1.0) {
        PASS
    } else {
        DENY_STATE
    }
}

fn start_new_wait(path: &Path) {
    if path.exists() {
        let _lock = FileLock::acquire(path);
        let (armed_at, _) = load_timer(path);
        if !save_timer(path, armed_at, 0.0) {
            eprintln!("cacheguard: failed to reset the beat count");
        }
    }
}

fn answer(payload: &Json, event_arg: &str) -> &'static str {
    let event = if event_arg.is_empty() {
        payload.get("hookEventName").and_then(Json::as_str).unwrap_or("")
    } else {
        event_arg
    };
    if event != "PreToolUse" {
        return PASS;
    }
    let call = payload.get("toolCall");
    let name = call.and_then(|c| c.get("name")).and_then(Json::as_str);
    let args = call.and_then(|c| c.get("args"));

    if name == Some("run_command") {
        if !args.and_then(|a| a.get("IsDaemon")).is_some_and(Json::is_true) {
            if let Some(path) = state_path(payload) {
                start_new_wait(&path);
            }
        }
        return PASS;
    }

    let prompt = args.and_then(|a| a.get("Prompt")).and_then(Json::as_str);
    let (args, prompt) = match (name, args, prompt) {
        (Some("schedule"), Some(a), Some(p)) if is_keepalive_prompt(p) => (a, p),
        _ => return PASS,
    };
    if !is_bounded_timer(prompt, args) {
        return DENY_SHAPE;
    }
    let cid = payload.get("conversationId").and_then(Json::as_str).unwrap_or("");
    let root = payload.get("rootConversationId").and_then(Json::as_str).unwrap_or("");
    if !root.is_empty() && root != cid {
        return DENY_SESSION;
    }
    let transcript = payload.get("transcriptPath").and_then(Json::as_str).unwrap_or("");
    match newest_model_and_context(transcript) {
        Some((model, context)) if model.contains("helium") && context >= MIN_CONTEXT => {}
        _ => return DENY_SESSION,
    }
    match state_path(payload) {
        Some(path) => arm_timer(&path),
        None => DENY_STATE,
    }
}

fn main() {
    let event_arg = env::args().nth(1).unwrap_or_default();
    let mut raw = String::new();
    let payload = match std::io::stdin().read_to_string(&mut raw) {
        Ok(_) => Parser::new(&raw).parse(),
        Err(_) => None,
    };
    println!("{}", payload.map_or(PASS, |p| answer(&p, &event_arg)));
}
