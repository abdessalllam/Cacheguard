use std::collections::BTreeMap;
use std::env;
use std::io::Read;

const DENY: &str = r#"{"decision":"deny","reason":"Cache-keepalive timers are disabled on every model: heartbeats cost about as much as the cache misses they avoid. Do not re-arm; end your turn and wait for the background task."}"#;

enum Json {
    Str(String),
    Obj(BTreeMap<String, Json>),
    Other,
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
            b't' => self.consume(b"true").map(|_| Json::Other),
            b'f' => self.consume(b"false").map(|_| Json::Other),
            b'n' => self.consume(b"null").map(|_| Json::Other),
            b'-' | b'0'..=b'9' => self.parse_num().map(|_| Json::Other),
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
            return Some(Json::Other);
        }
        loop {
            self.parse_val(depth)?;
            self.skip_ws();
            match self.b.get(self.i)? {
                b',' => self.i += 1,
                b']' => {
                    self.i += 1;
                    return Some(Json::Other);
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

fn is_denied(payload: &Json, event_arg: &str) -> bool {
    let event = if event_arg.is_empty() {
        payload.get("hookEventName").and_then(Json::as_str).unwrap_or("")
    } else {
        event_arg
    };
    let call = payload.get("toolCall");
    event == "PreToolUse"
        && call.and_then(|c| c.get("name")).and_then(Json::as_str) == Some("schedule")
        && call
            .and_then(|c| c.get("args"))
            .and_then(|a| a.get("Prompt"))
            .and_then(Json::as_str)
            .is_some_and(is_keepalive_prompt)
}

fn main() {
    let event_arg = env::args().nth(1).unwrap_or_default();
    let mut raw = String::new();
    let denied = std::io::stdin().read_to_string(&mut raw).is_ok()
        && Parser::new(&raw).parse().is_some_and(|p| is_denied(&p, &event_arg));
    println!("{}", if denied { DENY } else { "{}" });
}
