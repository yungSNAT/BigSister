//! Reads a JSONL file backwards from its end so large rollouts cost only the tail
//! after the records being looked for.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

/// Bytes read by the first step back from the end; each later step doubles the total.
const FIRST_STEP: u64 = 1 << 20;

/// Calls `visit` on each complete non-empty line of `path`, last line first, with any
/// trailing `\r` removed, until `visit` returns `false` or the scan reaches the start of
/// the file or `cap` bytes from its end.
pub fn lines_back(path: &Path, cap: u64, mut visit: impl FnMut(&str) -> bool) -> io::Result<()> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let floor = len.saturating_sub(cap);
    let mut pos = len;
    let mut carry = Vec::new();
    while pos > floor {
        let start = pos.saturating_sub((len - pos).max(FIRST_STEP)).max(floor);
        let size = usize::try_from(pos - start).unwrap_or(usize::MAX);
        let mut buf = vec![0; size];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut buf)?;
        buf.extend_from_slice(&carry);
        pos = start;
        let head = if pos == 0 {
            0
        } else if let Some(i) = buf.iter().position(|&b| b == b'\n') {
            i + 1
        } else {
            carry = buf;
            continue;
        };
        for line in buf[head..].rsplit(|&b| b == b'\n') {
            let line = String::from_utf8_lossy(line);
            let line = line.strip_suffix('\r').unwrap_or(&line);
            if !line.is_empty() && !visit(line) {
                return Ok(());
            }
        }
        carry = buf[..head.saturating_sub(1)].to_vec();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_file(tag: &str, text: &[u8]) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("bigsister-live-tail-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("t.jsonl");
        std::fs::write(&path, text).expect("write");
        (dir, path)
    }

    fn collect(tag: &str, text: &[u8], cap: u64) -> Vec<String> {
        let (dir, path) = temp_file(tag, text);
        let mut out = Vec::new();
        lines_back(&path, cap, |l| {
            out.push(l.to_owned());
            true
        })
        .expect("lines_back");
        let _ = std::fs::remove_dir_all(&dir);
        out
    }

    #[test]
    fn visits_lines_last_first_across_steps() {
        let long = "x".repeat(usize::try_from(FIRST_STEP).unwrap() + 7);
        let text = format!("first\r\n{long}\n\nmiddle é\nlast");
        assert_eq!(
            collect("steps", text.as_bytes(), u64::MAX),
            ["last", "middle é", long.as_str(), "first"]
        );
    }

    #[test]
    fn stops_at_cap_and_early_exit() {
        assert_eq!(collect("cap6", b"aaaa\nbb\ncc\n", 6), ["cc"]);
        assert_eq!(collect("cap7", b"aaaa\nbb\ncc\n", 7), ["cc", "bb"]);
        assert!(collect("empty", b"", 10).is_empty());

        let (dir, path) = temp_file("early", b"a\nb\nc\n");
        let mut seen = Vec::new();
        lines_back(&path, u64::MAX, |l| {
            seen.push(l.to_owned());
            l != "b"
        })
        .expect("lines_back");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(seen, ["c", "b"]);
    }

    #[test]
    fn reads_single_line_longer_than_first_step() {
        let huge = "a".repeat(usize::try_from(FIRST_STEP).unwrap() + 1024);
        let text = format!("first\n{huge}");
        let lines = collect("huge", text.as_bytes(), u64::MAX);
        assert_eq!(lines, [huge.as_str(), "first"]);
    }
}
