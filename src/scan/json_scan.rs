//! Strict, zero-allocation RFC 8259 JSON scanner for plain Claude transcript lines.
//!
//! Validates every token (UTF-8 strings, control bytes, escape sequences, surrogate pairs,
//! number syntax and finite `f64` range, and 128-level recursion depth) identically to
//! `serde_json::from_str::<Value>`, whilst skipping large unused fields such as
//! `message.content` in place without allocating scratch buffers.

use std::borrow::Cow;

use jiff::Timestamp;

use super::prune::{
    CompactId, OptLabel, OptU64, SlimAssistant, SlimCacheCreation, SlimParse, SlimUsage, SlimUser,
};
use crate::time::parse_ts;

/// Matches `serde_json::from_str::<Value>`'s default recursion limit (127 nested containers).
const MAX_DEPTH: usize = 127;

/// Returns `true` if any byte in `w` is `< 0x20`, `b'"'` or `b'\\'`.
#[inline]
fn has_stop_byte(w: u64) -> bool {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    let ctrl = w.wrapping_sub(LO * 0x20) & !w & HI;
    let q = w ^ (LO * u64::from(b'"'));
    let quote = q.wrapping_sub(LO) & !q & HI;
    let b = w ^ (LO * u64::from(b'\\'));
    let slash = b.wrapping_sub(LO) & !b & HI;
    (ctrl | quote | slash) != 0
}

#[inline]
fn find_str_stop(bytes: &[u8], mut i: usize) -> usize {
    let len = bytes.len();
    while i + 8 <= len {
        let chunk: [u8; 8] = bytes[i..i + 8].try_into().unwrap_or([0; 8]);
        if has_stop_byte(u64::from_ne_bytes(chunk)) {
            break;
        }
        i += 8;
    }
    while i < len && bytes[i] >= 0x20 && bytes[i] != b'"' && bytes[i] != b'\\' {
        i += 1;
    }
    i
}

struct Scanner<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
    has_raw_value_key: bool,
}

impl<'a> Scanner<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            depth: 0,
            has_raw_value_key: false,
        }
    }

    #[inline]
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    #[inline]
    fn expect(&mut self, b: u8) -> Result<(), ()> {
        if self.peek() == Some(b) {
            self.pos += 1;
            Ok(())
        } else {
            Err(())
        }
    }

    fn expect_bytes(&mut self, lit: &[u8]) -> Result<(), ()> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(())
        }
    }

    fn hex4(&mut self) -> Result<u16, ()> {
        let s = self.bytes.get(self.pos..self.pos + 4).ok_or(())?;
        let mut v = 0u16;
        for &b in s {
            let d = match b {
                b'0'..=b'9' => b - b'0',
                b'a'..=b'f' => b - b'a' + 10,
                b'A'..=b'F' => b - b'A' + 10,
                _ => return Err(()),
            };
            v = (v << 4) | u16::from(d);
        }
        self.pos += 4;
        Ok(v)
    }

    fn skip_escape(&mut self) -> Result<(), ()> {
        let esc = *self.bytes.get(self.pos).ok_or(())?;
        self.pos += 1;
        match esc {
            b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => Ok(()),
            b'u' => {
                let code = self.hex4()?;
                if (0xD800..=0xDBFF).contains(&code) {
                    self.expect_bytes(b"\\u")?;
                    let low = self.hex4()?;
                    if !(0xDC00..=0xDFFF).contains(&low) {
                        return Err(());
                    }
                } else if (0xDC00..=0xDFFF).contains(&code) {
                    return Err(());
                }
                Ok(())
            }
            _ => Err(()),
        }
    }

    #[inline]
    fn skip_string(&mut self) -> Result<(), ()> {
        self.expect(b'"')?;
        let bytes = self.bytes;
        let len = bytes.len();
        loop {
            let i = find_str_stop(bytes, self.pos);
            if i >= len {
                return Err(());
            }
            let b = bytes[i];
            if b == b'"' {
                self.pos = i + 1;
                return Ok(());
            }
            if b == b'\\' {
                self.pos = i + 1;
                self.skip_escape()?;
                continue;
            }
            return Err(());
        }
    }

    fn read_str(&mut self) -> Result<Cow<'a, str>, ()> {
        let quote_start = self.pos;
        self.expect(b'"')?;
        let bytes = self.bytes;
        let len = bytes.len();
        let i = find_str_stop(bytes, self.pos);
        if i >= len {
            return Err(());
        }
        if bytes[i] == b'"' {
            let s = &self.src[self.pos..i];
            self.pos = i + 1;
            return Ok(Cow::Borrowed(s));
        }
        self.pos = quote_start;
        self.skip_string()?;
        serde_json::from_str::<String>(&self.src[quote_start..self.pos])
            .map(Cow::Owned)
            .map_err(|_| ())
    }

    fn consume_digits(&mut self) -> Result<(), ()> {
        if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
            return Err(());
        }
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.pos += 1;
        }
        Ok(())
    }

    fn scan_int_part(&mut self, neg: bool) -> Result<(u64, bool), ()> {
        let mut val = 0u64;
        let mut overflow = false;
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if self.peek().is_some_and(|b| b.is_ascii_digit()) {
                    return Err(());
                }
            }
            Some(b'1'..=b'9') => {
                while let Some(b @ b'0'..=b'9') = self.peek() {
                    self.pos += 1;
                    if !neg && !overflow {
                        if let Some(next) = val
                            .checked_mul(10)
                            .and_then(|v| v.checked_add(u64::from(b - b'0')))
                        {
                            val = next;
                        } else {
                            overflow = true;
                        }
                    }
                }
            }
            _ => return Err(()),
        }
        Ok((val, overflow))
    }

    fn scan_number(&mut self) -> Result<OptU64, ()> {
        let start = self.pos;
        let neg = if self.peek() == Some(b'-') {
            self.pos += 1;
            true
        } else {
            false
        };
        let (int_val, int_overflow) = self.scan_int_part(neg)?;
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            self.consume_digits()?;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            self.consume_digits()?;
        }
        if !neg && !is_float && !int_overflow {
            return Ok(OptU64::Num(int_val));
        }
        let s = &self.src[start..self.pos];
        if is_float || int_overflow || s.parse::<i64>().is_err() {
            serde_json::from_str::<serde_json::Number>(s).map_err(|_| ())?;
        }
        Ok(OptU64::Other)
    }

    fn skip_value(&mut self) -> Result<(), ()> {
        self.skip_ws();
        match self.peek() {
            Some(b'"') => self.skip_string(),
            Some(b'{') => self.scan_object(|_, _| Ok(false)),
            Some(b'[') => {
                self.enter()?;
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(());
                }
                loop {
                    self.skip_value()?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            self.depth -= 1;
                            return Ok(());
                        }
                        _ => return Err(()),
                    }
                }
            }
            Some(b't') => self.expect_bytes(b"true"),
            Some(b'f') => self.expect_bytes(b"false"),
            Some(b'n') => self.expect_bytes(b"null"),
            Some(b'-' | b'0'..=b'9') => self.scan_number().map(|_| ()),
            _ => Err(()),
        }
    }

    #[inline]
    fn enter(&mut self) -> Result<(), ()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(());
        }
        Ok(())
    }

    /// Scans a JSON object, calling `on_field(key, self)` for each member. If `on_field`
    /// returns `Ok(false)`, this method skips the field value itself.
    fn scan_object(
        &mut self,
        mut on_field: impl FnMut(&str, &mut Self) -> Result<bool, ()>,
    ) -> Result<(), ()> {
        self.enter()?;
        self.expect(b'{')?;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(());
        }
        loop {
            self.skip_ws();
            let key = self.read_str()?;
            if key.as_ref() == "$serde_json::private::RawValue" {
                self.has_raw_value_key = true;
            }
            self.skip_ws();
            self.expect(b':')?;
            if !on_field(key.as_ref(), self)? {
                self.skip_value()?;
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(());
                }
                _ => return Err(()),
            }
        }
    }

    fn read_opt_label(&mut self) -> Result<OptLabel, ()> {
        self.skip_ws();
        if self.peek() == Some(b'"') {
            let s = self.read_str()?;
            Ok(OptLabel::Str(CompactId::from_str(s.as_ref())))
        } else {
            self.skip_value()?;
            Ok(OptLabel::Invalid)
        }
    }

    fn read_opt_cwd(&mut self) -> Result<OptLabel, ()> {
        self.skip_ws();
        if self.peek() == Some(b'n') {
            self.expect_bytes(b"null")?;
            return Ok(OptLabel::Missing);
        }
        self.read_opt_label()
    }

    fn read_opt_id(&mut self) -> Result<Option<CompactId>, ()> {
        match self.read_opt_label()? {
            OptLabel::Str(id) => Ok(Some(id)),
            OptLabel::Missing | OptLabel::Invalid => Ok(None),
        }
    }

    fn read_opt_ts(&mut self) -> Result<Option<Timestamp>, ()> {
        self.skip_ws();
        if self.peek() == Some(b'"') {
            let s = self.read_str()?;
            Ok(parse_ts(s.as_ref()))
        } else {
            self.skip_value()?;
            Ok(None)
        }
    }

    fn read_opt_u64(&mut self) -> Result<OptU64, ()> {
        self.skip_ws();
        match self.peek() {
            Some(b'n') => {
                self.expect_bytes(b"null")?;
                Ok(OptU64::Null)
            }
            Some(b'-' | b'0'..=b'9') => self.scan_number(),
            _ => {
                self.skip_value()?;
                Ok(OptU64::Other)
            }
        }
    }

    fn read_cache_creation(&mut self) -> Result<SlimCacheCreation, ()> {
        self.skip_ws();
        if self.peek() != Some(b'{') {
            self.skip_value()?;
            return Ok(SlimCacheCreation::Invalid);
        }
        let (mut five, mut hour) = (OptU64::Missing, OptU64::Missing);
        self.scan_object(|key, s| {
            match key {
                "ephemeral_5m_input_tokens" => five = s.read_opt_u64()?,
                "ephemeral_1h_input_tokens" => hour = s.read_opt_u64()?,
                _ => return Ok(false),
            }
            Ok(true)
        })?;
        Ok(SlimCacheCreation::Present { five, hour })
    }

    fn read_usage(&mut self) -> Result<Option<SlimUsage>, ()> {
        self.skip_ws();
        if self.peek() != Some(b'{') {
            self.skip_value()?;
            return Ok(None);
        }
        let mut u = SlimUsage::default();
        self.scan_object(|key, s| {
            match key {
                "input_tokens" => u.input = s.read_opt_u64()?,
                "output_tokens" => u.output = s.read_opt_u64()?,
                "cache_read_input_tokens" => u.cache_read = s.read_opt_u64()?,
                "cache_creation_input_tokens" => u.cache_write = s.read_opt_u64()?,
                "cache_creation" => u.cache_creation = s.read_cache_creation()?,
                _ => return Ok(false),
            }
            Ok(true)
        })?;
        Ok(Some(u))
    }

    fn read_message(&mut self, out: &mut SlimAssistant) -> Result<(), ()> {
        self.skip_ws();
        out.msg_id = None;
        out.model = None;
        out.usage = None;
        if self.peek() != Some(b'{') {
            self.skip_value()?;
            out.message_is_object = false;
            return Ok(());
        }
        out.message_is_object = true;
        self.scan_object(|key, s| {
            match key {
                "id" => out.msg_id = s.read_opt_id()?,
                "model" => out.model = s.read_opt_id()?,
                "usage" => out.usage = s.read_usage()?,
                _ => return Ok(false),
            }
            Ok(true)
        })
    }

    fn read_assistant_field(&mut self, key: &str, out: &mut SlimAssistant) -> Result<bool, ()> {
        match key {
            "type" => {
                self.skip_ws();
                if self.peek() == Some(b'"') {
                    out.is_assistant = self.read_str()?.as_ref() == "assistant";
                } else {
                    self.skip_value()?;
                    out.is_assistant = false;
                }
            }
            "uuid" => out.uuid = self.read_opt_id()?,
            "parentUuid" => out.parent_uuid = self.read_opt_id()?,
            "timestamp" => out.timestamp = self.read_opt_ts()?,
            "sessionId" => out.session_id = self.read_opt_id()?,
            "effort" => out.effort = self.read_opt_label()?,
            "attributionAgent" => out.attribution_agent = self.read_opt_label()?,
            "gitBranch" => out.git_branch = self.read_opt_id()?,
            "entrypoint" => out.entrypoint = self.read_opt_id()?,
            "cwd" => out.cwd = self.read_opt_cwd()?,
            "message" => self.read_message(out)?,
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn finish(mut self) -> Result<bool, ()> {
        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err(());
        }
        Ok(self.has_raw_value_key)
    }
}

/// Strictly validates `line` as JSON and returns its top-level `timestamp` if it is a
/// valid timestamp string.
pub(super) fn scan_first_timestamp(line: &str) -> Option<Timestamp> {
    scan_slim_user(line)?.timestamp
}

/// Strictly validates `line` as JSON and extracts only `(uuid, timestamp)`.
pub(super) fn scan_slim_user(line: &str) -> Option<SlimUser> {
    let mut sc = Scanner::new(line);
    sc.skip_ws();
    let mut out = SlimUser {
        uuid: None,
        timestamp: None,
    };
    if sc.peek() == Some(b'{') {
        sc.scan_object(|key, s| {
            match key {
                "uuid" => out.uuid = s.read_opt_id()?,
                "timestamp" => out.timestamp = s.read_opt_ts()?,
                _ => return Ok(false),
            }
            Ok(true)
        })
        .ok()?;
    } else {
        sc.skip_value().ok()?;
    }
    if sc.finish().ok()? {
        let v = serde_json::from_str::<serde_json::Value>(line).ok()?;
        let str_field = |k| v.get(k).and_then(serde_json::Value::as_str);
        return Some(SlimUser {
            uuid: str_field("uuid").map(CompactId::from_str),
            timestamp: str_field("timestamp").and_then(parse_ts),
        });
    }
    Some(out)
}

/// Strictly validates `line` as JSON and extracts only the metadata fields read by
/// `Feed`, `Models`, `Cache` and `Startup`, requesting `Fallback` on reserved serde keys.
pub(super) fn scan_slim_assistant(line: &str) -> SlimParse<SlimAssistant> {
    let mut sc = Scanner::new(line);
    sc.skip_ws();
    let mut out = SlimAssistant::default();
    let body = if sc.peek() == Some(b'{') {
        sc.scan_object(|key, s| s.read_assistant_field(key, &mut out))
    } else {
        sc.skip_value()
    };
    if body.is_err() {
        return SlimParse::Invalid;
    }
    match sc.finish() {
        Ok(true) => SlimParse::Fallback,
        Ok(false) => SlimParse::Parsed(out),
        Err(()) => SlimParse::Invalid,
    }
}
