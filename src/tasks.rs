use super::{tab_title, task, visible_list};
use std::{fs, io::Write, path::Path};

const HELP: &str = "todo check FILE\ntodo add FILE 'Next/Project/Group' P0 'Title' [--status 'In progress'] [--note 'Detail']\ntodo update FILE 'Exact title' [--title NEW] [--priority P1] [--status Done] [--under 'Done/Project/Group'] [--note 'Detail']";

fn uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
        && s.bytes().any(|b| b != b'0' && b != b'-')
}

fn date(s: &str) -> bool {
    if s.len() != 10
        || !s.is_ascii()
        || !s.bytes().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
    {
        return false;
    }
    let y: u32 = s[..4].parse().unwrap();
    let d: u32 = s[8..].parse().unwrap();
    let max = match &s[5..7] {
        "02" => 28 + u32::from(y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)),
        "04" | "06" | "09" | "11" => 30,
        "01" | "03" | "05" | "07" | "08" | "10" | "12" => 31,
        _ => 0,
    };
    y > 0 && (1..=max).contains(&d)
}

fn origin(line: &str) -> Option<&str> {
    let content = line.strip_prefix("  <!-- ")?.strip_suffix(" -->")?;
    let (source, last) = content
        .split_once(" updated: ")
        .map_or((content, None), |(s, u)| (s, Some(u)));
    if last.is_some_and(|s| !uuid(s)) {
        return None;
    }
    if source == "legacy" {
        return Some(source);
    }
    let (id, created) = source.strip_prefix("session: ")?.split_once(" created: ")?;
    (uuid(id) && date(created)).then_some(source)
}

pub fn errors(text: &str) -> Vec<String> {
    let body = visible_list(text);
    let first = text[..text.len() - body.len()]
        .bytes()
        .filter(|b| *b == b'\n')
        .count()
        + 1;
    let mut lines = body.lines().enumerate().peekable();
    let mut errors = vec![];
    let mut title = None;
    let mut section = false;
    while let Some((i, line)) = lines.next() {
        let mut warn = |msg: &str| errors.push(format!("{}: {msg}", first + i));
        if let Some((level, name)) = line
            .split_once(' ')
            .filter(|(s, _)| !s.is_empty() && s.bytes().all(|b| b == b'#'))
        {
            let name = name.trim();
            match level {
                "#" if title.is_none() && !name.is_empty() => title = Some(name),
                "##" if title.is_some() && matches!(name, "Next" | "Waiting" | "Done") => {
                    section = true
                }
                "###"
                    if section
                        && !name.is_empty()
                        && !title.is_some_and(|t| name.eq_ignore_ascii_case(t)) =>
                {
                    ()
                }
                _ => warn("Use one # title, ## Next/Waiting/Done and a distinct ### subsection"),
            }
        }
        if let Some((_, priority, title)) = task(line) {
            if priority == "—" {
                warn("Expected priority P0–P3");
            }
            if title.trim().is_empty()
                || matches!(
                    title.trim(),
                    "P0" | "P1" | "P2" | "P3" | "In progress:" | "Blocked:" | "Waiting:" | "To do:"
                )
            {
                warn("Missing task title");
            }
            if lines.next_if(|(_, s)| origin(s).is_some()).is_none() {
                warn("Missing or invalid session, creation date or update metadata");
            }
        } else if task(line.trim_start()).is_some() || line.starts_with("- ") {
            warn("Expected - [ ] or - [x] followed by priority and title");
        } else if line.trim_start().starts_with("<!--") {
            warn("Unexpected or invalid metadata");
        }
    }
    errors
}

pub fn display(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in visible_list(text).split_inclusive('\n') {
        if !line.trim_start().starts_with("<!--") {
            out.push_str(line);
        }
    }
    out
}

fn destination(lines: &mut Vec<String>, path: &str) -> Result<usize, String> {
    let mut start = 0;
    let mut end = lines.len();
    for (depth, name) in path.split('/').enumerate() {
        if depth > 1
            || name.trim().is_empty()
            || (depth == 0 && !matches!(name, "Next" | "Waiting" | "Done"))
        {
            return Err("Expected Next, Waiting or Done with optional /Subsection".into());
        }
        let level = depth + 2;
        let heading = format!("{} {name}", "#".repeat(level));
        let mut hits = (start..end).filter(|&i| lines[i] == heading);
        if let Some(i) = hits.next() {
            if hits.next().is_some() {
                return Err("Ambiguous destination".into());
            }
            start = i + 1;
            end = (start..end)
                .find(|&j| {
                    lines[j].split_once(' ').is_some_and(|(p, _)| {
                        !p.is_empty() && p.len() <= level && p.bytes().all(|b| b == b'#')
                    })
                })
                .unwrap_or(end);
        } else {
            if end > 0 && !lines[end - 1].is_empty() && !lines[end - 1].starts_with('#') {
                lines.insert(end, String::new());
                end += 1;
            }
            lines.insert(end, heading);
            end += 1;
            start = end;
        }
    }
    end = (start..end)
        .find(|&i| lines[i].starts_with('#'))
        .unwrap_or(end);
    while end > start && lines[end - 1].is_empty() {
        end -= 1;
    }
    Ok(end)
}

fn change(
    text: &str,
    command: &str,
    args: &[String],
    session: &str,
    today: &str,
) -> Result<String, String> {
    if !uuid(session) {
        return Err("A full PI_SESSION_ID from OMP is required".into());
    }
    if args
        .iter()
        .any(|s| s.trim().is_empty() || s.contains(['\n', '\r']) || s.contains("<!--"))
    {
        return Err("Use nonempty single-line values without metadata".into());
    }
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let mut notes = vec![];
    let mut position = None;
    let mut under = None;
    let (mut status, mut priority, mut title, source, opts) = match (command, args) {
        ("add", [path, p, t, rest @ ..]) => {
            under = Some(path.as_str());
            (
                "To do",
                p.as_str(),
                t.as_str(),
                format!("session: {session} created: {today}"),
                rest,
            )
        }
        ("update", [old, rest @ ..]) if !rest.is_empty() => {
            let mut matches = lines
                .iter()
                .enumerate()
                .filter(|(_, l)| task(l).is_some_and(|(_, _, t)| t == old));
            let (i, _) = matches.next().ok_or("Task not found")?;
            if matches.next().is_some() {
                return Err("Ambiguous task title".into());
            }
            let (s, p, _) = task(text.lines().nth(i).unwrap()).unwrap();
            let source = origin(&lines[i + 1])
                .ok_or("Invalid task metadata")?
                .to_string();
            let n = lines[i + 2..]
                .iter()
                .take_while(|l| l.starts_with("  - "))
                .count();
            notes.extend(lines.drain(i..i + 2 + n).skip(2));
            position = Some(i);
            (s, p, old.as_str(), source, rest)
        }
        _ => return Err(HELP.into()),
    };
    for pair in opts.chunks(2) {
        let [key, value] = pair else {
            return Err(HELP.into());
        };
        match key.as_str() {
            "--status" => status = value,
            "--priority" => priority = value,
            "--title" => title = value,
            "--under" => under = Some(value),
            "--note" => notes.push(format!("  - {value}")),
            _ => return Err(HELP.into()),
        }
    }
    if lines
        .iter()
        .any(|l| task(l).is_some_and(|(_, _, t)| t == title))
    {
        return Err("Duplicate task title".into());
    }
    let mark = if status == "Done" { "x" } else { " " };
    let prefix = if matches!(status, "To do" | "Done") {
        String::new()
    } else {
        format!("{status}: ")
    };
    let row = format!("- [{mark}] {priority} {prefix}{title}");
    if task(&row) != Some((status, priority, title)) || priority == "—" || title.trim() != title {
        return Err("Invalid status, priority or title".into());
    }
    let at = match under {
        Some(path) => destination(&mut lines, path)?,
        None => position.unwrap(),
    };
    lines.splice(
        at..at,
        [row, format!("  <!-- {source} updated: {session} -->")]
            .into_iter()
            .chain(notes),
    );
    Ok(lines.join("\n") + "\n")
}

pub fn run(root: &Path, args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let [cmd, file, rest @ ..] = args else {
        return Err(HELP.into());
    };
    if tab_title(file).is_none() || file.contains('/') {
        return Err("Expected TODO.md or TODO-Name.md".into());
    }
    let path = root.join(file);
    let lock = fs::File::open(root)?;
    lock.lock()?;
    if path.is_symlink() {
        return Err("Refusing symlink".into());
    }
    let exists = path.try_exists()?;
    let text = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if cmd == "add" && e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let validate = |s: &str| -> Result<(), String> {
        let issues = errors(s);
        if issues.is_empty() {
            Ok(())
        } else {
            Err(issues
                .iter()
                .map(|i| format!("{file}:{i}"))
                .collect::<Vec<_>>()
                .join("\n"))
        }
    };
    validate(&text)?;
    if cmd == "check" {
        return Ok(());
    }
    let session =
        std::env::var("PI_SESSION_ID").map_err(|_| "Run inside OMP: PI_SESSION_ID is required")?;
    let today: String = rusqlite::Connection::open_in_memory()?.query_row(
        "SELECT date('now','localtime')",
        [],
        |r| r.get(0),
    )?;
    let template;
    let base = if text.is_empty() {
        template = format!(
            "# {}\n\n## Next\n\n## Waiting\n\n## Done\n",
            tab_title(file).unwrap()
        );
        &template
    } else {
        &text
    };
    let result = change(base, cmd, rest, &session, &today)?;
    validate(&result)?;
    let temp = root.join(format!(".todo-{}.tmp", std::process::id()));
    let out = fs::File::create_new(&temp)?;
    let write = || -> std::io::Result<()> {
        if exists {
            out.set_permissions(path.metadata()?.permissions())?;
        }
        (&out).write_all(result.as_bytes())?;
        out.sync_all()?;
        if exists != path.try_exists()? || (exists && fs::read_to_string(&path)? != text) {
            return Err(std::io::Error::other("File changed; retry"));
        }
        fs::rename(&temp, &path)
    };
    if let Err(e) = write() {
        let _ = fs::remove_file(temp);
        return Err(e.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: &str = "01234567-89ab-7abc-8123-0123456789ab";
    const B: &str = "abcdeabc-1234-7000-abcd-abcdefabcdef";
    #[test]
    fn edits_preserve_hidden_origin_and_notes() {
        let added = change(
            "# Tasks\n## Next\n",
            "add",
            &[
                "Next/Work".into(),
                "P0".into(),
                "Review".into(),
                "--note".into(),
                "Evidence".into(),
            ],
            A,
            "2024-02-29",
        )
        .unwrap();
        let moved = change(
            &added,
            "update",
            &[
                "Review".into(),
                "--status".into(),
                "Done".into(),
                "--under".into(),
                "Done/Work".into(),
            ],
            B,
            "2026-12-17",
        )
        .unwrap();
        assert!(errors(&moved).is_empty());
        assert!(moved.contains(&format!("session: {A} created: 2024-02-29 updated: {B}")));
        let shown = display(&moved);
        assert!(shown.contains("## Done\n### Work\n- [x] P0 Review\n  - Evidence"));
        assert!(!shown.contains(A) && !shown.contains(B));
    }
    #[test]
    fn rejects_repeated_titles_and_extra_heading_levels() {
        assert!(errors("# Optimization\n## Next\n### Aurora").is_empty());
        assert_eq!(
            errors("# Optimization\n## Next\n### Optimization\n#### Aurora").len(),
            2
        );
        assert!(destination(&mut vec![], "Next/Optimization/Aurora").is_err());
    }
    #[test]
    fn invalid_manual_edits_are_reported_and_redacted() {
        assert!(
            errors("- [ ] P0 Review\n  <!-- legacy -->\n  - [SEC](https://www.sec.gov/)")
                .is_empty()
        );
        let text = format!(
            "# Tasks\n- [ ] P9 Review\n  <!-- session: {A} created: 2025-02-29 -->\n- [ ] P0 Missing\n"
        );
        let issues = errors(&text);
        assert!(issues.iter().any(|s| s.starts_with("2:")));
        assert!(issues.iter().any(|s| s.starts_with("4:")));
        assert!(!display(&text).contains(A));
        assert!(!uuid("01234567"));
        assert!(errors("- [ ] P0 Old\n  <!-- legacy -->").is_empty());
    }
}
