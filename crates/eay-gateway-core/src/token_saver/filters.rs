//! Which filter fits a command, and the filters that are not from RTK.

use super::rtk;

type Filter = fn(&str) -> Option<String>;

pub(super) fn for_command(command: &str) -> Option<Filter> {
    let words = words(command)?;
    let words: Vec<&str> = words.iter().map(String::as_str).skip_while(|w| is_assignment(w)).collect();
    let (first, args) = words.split_first()?;
    let program = first.rsplit(['/', '\\']).next()?.trim_end_matches(".exe");
    let has = |names: &[&str]| args.iter().any(|a| names.contains(a));
    let filter: Filter = match program {
        "git" => return git(args),
        "grep" | "egrep" | "rg" if !has(&["--files", "--json"]) => rtk::group_matches,
        "rg" if has(&["--files"]) => rtk::group_paths,
        "find" if !["-exec", "-ls", "-print0", "-printf", "-delete"].iter().any(|f| args.iter().any(|a| a.starts_with(f))) => {
            rtk::group_paths
        }
        "fd" if !has(&["-l", "-0", "-x", "-X"]) => rtk::group_paths,
        "ls" if args.iter().any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('l')) => long_listing,
        "journalctl" => repeated_lines,
        "docker" | "podman" | "kubectl" if has(&["logs"]) => repeated_lines,
        "cat" | "tail" | "head" if args.last().is_some_and(|a| a.ends_with(".log")) => repeated_lines,
        _ if runs_tests(program, args) => test_run,
        _ => return None,
    };
    Some(filter)
}

fn git(args: &[&str]) -> Option<Filter> {
    let mut args = args.iter();
    loop {
        match *args.next()? {
            "-C" | "-c" => args.next().map(|_| ())?,
            "status" => return Some(status),
            // `show HEAD:file` prints a file; the other options print a diff in another form.
            "diff" | "show" if args.any(|a| a.contains(':') || a.starts_with("--word-diff") || a.starts_with("--color")) => return None,
            "diff" | "show" => return Some(rtk::compact_diff),
            "grep" => return Some(rtk::group_matches),
            "ls-files" => return Some(rtk::group_paths),
            option if option.starts_with('-') => {}
            _ => return None,
        }
    }
}

fn runs_tests(program: &str, args: &[&str]) -> bool {
    const TOOLS: &[&str] = &["pytest", "vitest", "jest", "mocha"];
    const RUNNERS: &[&str] =
        &["cargo", "go", "npm", "pnpm", "yarn", "bun", "npx", "bunx", "uv", "poetry", "python", "python3", "node", "deno"];
    TOOLS.contains(&program)
        || RUNNERS.contains(&program)
            && args.iter().take(3).any(|a| TOOLS.contains(a) || matches!(*a, "test" | "nextest" | "--test") || a.starts_with("test:"))
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

/// The words of a single command, also after `cd … &&`. None if anything else could change what is
/// printed: a pipe, a second command, a redirect.
fn words(command: &str) -> Option<Vec<String>> {
    let (mut words, mut word, mut quote): (Vec<String>, Option<String>, Option<char>) = (Vec::new(), None, None);
    let mut chars = command.trim().chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None | Some('"'), '\\') => word.get_or_insert_default().push(chars.next()?),
            (Some(_), _) => word.get_or_insert_default().push(c),
            (None, '&') if chars.next_if_eq(&'&').is_some() => {
                words.extend(word.take());
                if words.first().is_none_or(|w| w != "cd") {
                    return None;
                }
                words.clear();
            }
            (None, '>') if word.as_deref() == Some("2") => {
                let target: String = std::iter::from_fn(|| chars.next_if(|c| !c.is_whitespace())).collect();
                if target != "&1" && target != "/dev/null" {
                    return None;
                }
                word = None;
            }
            (None, '|' | '&' | ';' | '<' | '>' | '`' | '(' | ')' | '\n') => return None,
            (None, c) if c.is_whitespace() => words.extend(word.take()),
            (None, c) => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    quote.is_none().then_some(words)
}

/// `git status` without its hints.
fn status(output: &str) -> Option<String> {
    Some(output.lines().filter(|l| !l.trim_start().starts_with("(use \"git ")).collect::<Vec<_>>().join("\n"))
}

/// `ls -l` without modes, owners and dates: size and name, folders with a slash.
fn long_listing(output: &str) -> Option<String> {
    let entry = |line: &str| -> Option<String> {
        let kind = line.chars().next().filter(|c| "-dlbcps".contains(*c))?;
        let mut rest = line;
        let mut fields = Vec::new();
        for _ in 0..8 {
            let (field, tail) = rest.split_once(char::is_whitespace)?;
            fields.push(field);
            rest = tail.trim_start();
        }
        // mode links owner group size month day time name; other layouts stay as they are.
        (fields[4].starts_with(|c: char| c.is_ascii_digit()) && fields[0].len() >= 10 && fields[5].chars().all(char::is_alphabetic))
            .then_some(())?;
        Some(if kind == 'd' { format!("{rest}/") } else { format!("{} {rest}", fields[4]) })
    };
    let lines = output.lines().filter(|l| !l.strip_prefix("total ").is_some_and(|n| n.trim().parse::<u64>().is_ok()));
    Some(lines.map(|l| entry(l).unwrap_or_else(|| l.to_string())).collect::<Vec<_>>().join("\n"))
}

/// Folds lines in a row that differ only in times, ids and other long numbers. Short numbers count, as
/// they may be a status code.
fn repeated_lines(output: &str) -> Option<String> {
    let shape = |line: &str| -> String {
        let mask = |word: &str| {
            if word.bytes().filter(u8::is_ascii_digit).count() < 4 {
                return word.to_string();
            }
            let part = |p: &str| if p.contains(|c: char| c.is_ascii_digit()) { "#".to_string() } else { p.to_string() };
            word.split_inclusive(|c: char| !c.is_alphanumeric()).map(part).collect()
        };
        line.split_whitespace().map(mask).collect::<Vec<String>>().join(" ")
    };
    let mut out: Vec<String> = Vec::new();
    let lines: Vec<&str> = output.lines().collect();
    let mut at = 0;
    while at < lines.len() {
        let first = shape(lines[at]);
        let run = 1 + lines[at + 1..].iter().take_while(|l| shape(l) == first).count();
        if run > 2 {
            out.push(lines[at].to_string());
            out.push(format!("  [{} more lines like this, last: {}]", run - 1, lines[at + run - 1].trim()));
        } else {
            out.extend(lines[at..at + run].iter().map(|l| l.to_string()));
        }
        at += run;
    }
    Some(out.join("\n"))
}

/// A test run without the lines of passing tests and build progress.
fn test_run(output: &str) -> Option<String> {
    let passing = |line: &str| {
        let t = line.trim();
        let cargo = t.starts_with("test ") && t.ends_with("... ok");
        let build = ["Compiling ", "Downloading ", "Downloaded ", "Checking "].iter().any(|p| t.starts_with(p));
        let go = ["=== RUN", "=== PAUSE", "=== CONT", "--- PASS:"].iter().any(|p| t.starts_with(p));
        let check = ["✓ ", "✔ ", "√ "].iter().any(|p| t.starts_with(p));
        // tests/test_a.py::test_x PASSED [ 5%], or tests/test_a.py ..... [ 40%]
        let result = t.strip_suffix("%]").and_then(|t| t.rsplit_once('[')).map_or(t, |(r, _)| r.trim_end());
        let dots = result.rsplit_once(' ').is_some_and(|(file, d)| file.trim_end().ends_with(".py") && d.chars().all(|c| c == '.'));
        cargo || build || go || check || dots || (result.contains("::") && result.ends_with(" PASSED"))
    };
    let kept: Vec<&str> = output.lines().filter(|l| !passing(l)).collect();
    let left_out = output.lines().count() - kept.len();
    (left_out > 0).then(|| format!("{}\n[{left_out} lines on passing tests and build progress left out]", kept.join("\n")))
}
