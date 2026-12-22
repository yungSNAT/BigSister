//! Explicit shell exit masks, including commands passed to ssh and shell -c.

use super::{
    Segment, command_words, depths, expected, fails, option_changes, program, runs_tests, scopes,
    split, ssh_remote, status_read_after,
};

/// Look through up to two execution boundaries, e.g. ssh followed by bash -lc.
#[must_use]
pub fn masks_exit(cmd: &str) -> bool {
    masks(cmd, 2)
}

fn masks(cmd: &str, remaining: u8) -> bool {
    if !cmd.contains([';', '|', '\n']) {
        return false;
    }
    let segs = split(cmd);
    let mut open = Vec::new();
    let all: Vec<_> = segs.iter().map(|s| scopes(&s.raw, &mut open)).collect();
    let depth = depths(&all);
    let mut disabled = false;
    for (i, seg) in segs.iter().enumerate() {
        let words = command_words(&seg.words);
        if remaining
            .checked_sub(1)
            .is_some_and(|left| nested(&words, left))
        {
            return true;
        }
        if disabled && runs_tests(&words) && replaced(&segs, &depth, i) {
            return true;
        }
        if seg.piped || seg.background {
            continue;
        }
        let prev = segs[..i].last();
        if depth[i].0 == 0
            && !prev.is_some_and(|p| p.piped || p.or)
            && let Some(enabled) = option_changes(&words).errexit
        {
            disabled = !enabled;
        }
        let Some((next, rest)) = segs[i + 1..].split_first() else {
            break;
        };
        if seg.and {
            continue;
        }
        let chained = prev.is_some_and(|p| p.and || p.or || p.piped);
        if !chained && expected(seg) {
            continue;
        }
        if fallback(seg, next, rest) {
            return true;
        }
    }
    false
}

/// After set +e, a command after the whole pipeline can replace the runner's status.
fn replaced(segs: &[Segment], depth: &[(usize, usize)], i: usize) -> bool {
    let mut commands = segs[i..].iter().skip_while(|s| s.piped);
    let Some(end) = commands.next() else {
        return false;
    };
    if end.and || end.or || end.background {
        return false;
    }
    let Some(next) = commands.next() else {
        return false;
    };
    !fails(next, commands.next().is_none()) && !status_read_after(segs, depth, i, true)
}

fn fallback(seg: &Segment, next: &Segment, rest: &[Segment]) -> bool {
    let words = command_words(&next.words);
    let fallback = match words.as_slice() {
        ["exit", "0"] => return true,
        ["true"] | [":"] => true,
        ["echo", ..] => seg.or,
        _ => false,
    };
    fallback && (next.or || !rest.first().is_some_and(|s| fails(s, rest.len() == 1)))
}

fn nested(words: &[&str], remaining: u8) -> bool {
    let Some((exe, args)) = words.split_first() else {
        return false;
    };
    match program(exe).as_str() {
        "ssh" => ssh_remote(args).is_some_and(|s| masks(&s, remaining)),
        "sh" | "bash" | "dash" | "zsh" | "ksh" => {
            let mut flags = args.iter();
            let mut command = false;
            while let Some(arg) = flags.next() {
                match *arg {
                    "--rcfile" | "--init-file" => {
                        flags.next();
                    }
                    "--" | "-" => {
                        return command && flags.next().is_some_and(|s| masks(s, remaining));
                    }
                    a if a.starts_with("--") => continue,
                    a if a.starts_with(['-', '+']) => {
                        command |= a.starts_with('-') && a.contains('c');
                        if a.contains(['o', 'O']) {
                            flags.next();
                        }
                    }
                    body => return command && masks(body, remaining),
                }
            }
            false
        }
        _ => false,
    }
}
