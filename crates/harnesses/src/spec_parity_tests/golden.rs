//! Compact golden storage for the spec parity dump.
//!
//! The dump is a sequence of cases, each starting with a `--- <case-id>` header line. The golden
//! file records every case in dump order as one of:
//!
//! - `+ <case-id>` followed by the case text, every line indented by two spaces. One
//!   representative rendering case per (harness, kind), plus one shared-skill case, is kept in full
//!   so reviewers can read what each harness actually emits.
//! - `= <digest> <case-id>` where `<digest>` is the first 96 bits (24 hex characters) of the
//!   SHA-256 of the case text. Truncation keeps the file small while leaving accidental collisions
//!   out of reach.
//!
//! Lines starting with `#` are comments.
//!
//! On mismatch the test reports the first differing case: a line diff when the golden holds its
//! full text, otherwise both digests and the full actual text. The complete actual dump is also
//! written to the system temp directory for side-by-side inspection.
//!
//! `KITLING_UPDATE_GOLDEN=1` rewrites the compact golden. `KITLING_UPDATE_GOLDEN=expand` does the
//! same but also records every case that changed (or is new) in full text, so the version-control
//! diff of an intentional change is readable; run with `=1` afterwards to compact it again.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;

const UPDATE_ENV: &str = "KITLING_UPDATE_GOLDEN";
const HEADER_PREFIX: &str = "--- ";
const DIGEST_HEX_LEN: usize = 24;
const CONTEXT_LINES: usize = 2;

struct Case<'a> {
    id: &'a str,
    text: String,
}

#[derive(Clone, Debug)]
enum Expected {
    Full(String),
    Digest(String),
}

fn split_cases(output: &str) -> Vec<Case<'_>> {
    let mut cases: Vec<Case<'_>> = Vec::new();
    for line in output.lines() {
        if let Some(id) = line.strip_prefix(HEADER_PREFIX) {
            assert!(
                cases.iter().all(|case| case.id != id),
                "duplicate spec parity case id {id}"
            );
            cases.push(Case {
                id,
                text: String::new(),
            });
        } else if let Some(case) = cases.last_mut() {
            case.text.push_str(line);
            case.text.push('\n');
        } else {
            panic!("spec parity dump must start with a `--- <case-id>` header, found {line:?}");
        }
    }
    cases
}

fn digest(text: &str) -> String {
    let mut hex = domain::digest::sha256_hex(text);
    hex.truncate(DIGEST_HEX_LEN);
    hex
}

fn representative_group(id: &str) -> Option<String> {
    if id.starts_with("static/") || id.starts_with("env-") {
        return None;
    }
    if id.starts_with("shared/") {
        return Some("shared".to_owned());
    }
    let label = id.split('/').next()?;
    let harness = id.rsplit('/').next()?;
    let kind = label.split('-').next()?;
    Some(format!("{kind} {harness}"))
}

fn parse_golden(text: &str) -> Result<Vec<(String, Expected)>, String> {
    let mut entries: Vec<(String, Expected)> = Vec::new();
    for line in text.lines() {
        if line.starts_with('#') {
            continue;
        }
        // Editors may strip the indentation of blank text lines, so an empty line inside a
        // full-text case is an empty text line; elsewhere it is ignored.
        if line.is_empty() {
            if let Some((_, Expected::Full(text))) = entries.last_mut() {
                text.push('\n');
            }
            continue;
        }
        if let Some(id) = line.strip_prefix("+ ") {
            entries.push((id.to_owned(), Expected::Full(String::new())));
        } else if let Some(rest) = line.strip_prefix("= ") {
            let (hash, id) = rest
                .split_once(' ')
                .ok_or_else(|| format!("malformed golden digest line {line:?}"))?;
            entries.push((id.to_owned(), Expected::Digest(hash.to_owned())));
        } else if let Some(body) = line.strip_prefix("  ") {
            match entries.last_mut() {
                Some((_, Expected::Full(text))) => {
                    text.push_str(body);
                    text.push('\n');
                }
                _ => return Err(format!("golden text line outside a `+` case: {line:?}")),
            }
        } else {
            return Err(format!("unrecognised golden line {line:?}"));
        }
    }
    Ok(entries)
}

fn render_golden(
    cases: &[Case<'_>],
    previous: &BTreeMap<String, Expected>,
    expand: bool,
) -> String {
    let mut output = String::from(
        "# Kitling spec parity golden (compact); format documented in \
         crates/harnesses/src/spec_parity_tests/golden.rs.\n\
         # Regenerate for an intentional change: KITLING_UPDATE_GOLDEN=1 cargo test -p harnesses spec_parity\n",
    );
    let mut groups = Vec::new();
    for case in cases {
        let representative = representative_group(case.id).is_some_and(|group| {
            let first = !groups.contains(&group);
            groups.push(group);
            first
        });
        let changed = !previous
            .get(case.id)
            .is_some_and(|expected| matches_expected(expected, &case.text));
        if representative || (expand && changed) {
            let _ = writeln!(output, "+ {}", case.id);
            for line in case.text.lines() {
                let _ = writeln!(output, "  {line}");
            }
        } else {
            let _ = writeln!(output, "= {} {}", digest(&case.text), case.id);
        }
    }
    output
}

fn matches_expected(expected: &Expected, text: &str) -> bool {
    match expected {
        Expected::Full(full) => full == text,
        Expected::Digest(hash) => *hash == digest(text),
    }
}

fn line_diff(expected: &str, actual: &str) -> String {
    let left = expected.lines().collect::<Vec<_>>();
    let right = actual.lines().collect::<Vec<_>>();
    let mut table = vec![vec![0_usize; right.len() + 1]; left.len() + 1];
    for i in (0..left.len()).rev() {
        for j in (0..right.len()).rev() {
            table[i][j] = if left[i] == right[j] {
                table[i + 1][j + 1] + 1
            } else {
                table[i + 1][j].max(table[i][j + 1])
            };
        }
    }
    let mut ops = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < left.len() || j < right.len() {
        if i < left.len() && j < right.len() && left[i] == right[j] {
            ops.push((' ', left[i]));
            i += 1;
            j += 1;
        } else if i < left.len() && (j == right.len() || table[i + 1][j] >= table[i][j + 1]) {
            ops.push(('-', left[i]));
            i += 1;
        } else {
            ops.push(('+', right[j]));
            j += 1;
        }
    }
    let near_change = |index: usize| {
        let start = index.saturating_sub(CONTEXT_LINES);
        let end = (index + CONTEXT_LINES + 1).min(ops.len());
        ops[start..end].iter().any(|(op, _)| *op != ' ')
    };
    let mut diff = String::new();
    let mut elided = false;
    for (index, (op, line)) in ops.iter().enumerate() {
        if near_change(index) {
            let _ = writeln!(diff, "{op} {line}");
            elided = false;
        } else if !elided {
            diff.push_str("  ...\n");
            elided = true;
        }
    }
    diff
}

pub(super) fn check(path: &str, output: &str) {
    let cases = split_cases(output);
    let existing = fs::read_to_string(path).unwrap_or_default();
    let parsed = parse_golden(&existing);

    if let Some(mode) = std::env::var_os(UPDATE_ENV) {
        // An unreadable or legacy golden simply means every case counts as changed.
        let previous = parsed
            .unwrap_or_default()
            .into_iter()
            .collect::<BTreeMap<_, _>>();
        let rendered = render_golden(&cases, &previous, mode == "expand");
        fs::write(path, rendered).unwrap_or_else(|error| panic!("golden write: {error}"));
        return;
    }
    let entries = parsed.unwrap_or_else(|error| panic!("spec parity golden {path}: {error}"));
    let previous = entries.iter().cloned().collect::<BTreeMap<_, _>>();
    assert!(
        !entries.is_empty(),
        "spec parity golden {path} is missing or empty; run with {UPDATE_ENV}=1"
    );

    let mut report = String::new();
    let actual_ids = cases.iter().map(|case| case.id).collect::<Vec<_>>();
    let golden_ids = entries
        .iter()
        .map(|(id, _)| id.as_str())
        .collect::<Vec<_>>();
    let missing = golden_ids
        .iter()
        .filter(|id| !actual_ids.contains(id))
        .collect::<Vec<_>>();
    let added = actual_ids
        .iter()
        .filter(|id| !golden_ids.contains(id))
        .collect::<Vec<_>>();
    if !missing.is_empty() || !added.is_empty() {
        let _ = writeln!(
            report,
            "case set changed; missing from dump: {missing:?}; not in golden: {added:?}"
        );
    } else if actual_ids != golden_ids {
        let _ = writeln!(report, "case order changed");
    }
    if let Some(case) = cases.iter().find(|case| {
        previous
            .get(case.id)
            .is_some_and(|expected| !matches_expected(expected, &case.text))
    }) {
        match previous.get(case.id) {
            Some(Expected::Full(expected)) => {
                let _ = write!(
                    report,
                    "first mismatching case `{}` (--- golden, +++ actual):\n{}",
                    case.id,
                    line_diff(expected, &case.text)
                );
            }
            Some(Expected::Digest(expected)) => {
                let _ = writeln!(
                    report,
                    "first mismatching case `{}`: golden digest {expected}, actual {}.\n\
                     The golden stores only a digest for this case; actual text:",
                    case.id,
                    digest(&case.text),
                );
                for line in case.text.lines() {
                    let _ = writeln!(report, "  {line}");
                }
                let _ = writeln!(
                    report,
                    "Rerun with {UPDATE_ENV}=expand to record changed cases in full for review."
                );
            }
            None => {}
        }
    }
    if report.is_empty() {
        return;
    }
    let dump = std::env::temp_dir().join("kitling-spec-parity.actual");
    let written = fs::write(&dump, output).is_ok();
    panic!(
        "spec parity drifted from the golden dump.\n{report}{}",
        if written {
            format!("Full actual dump: {}\n", dump.display())
        } else {
            String::new()
        }
    );
}

proptest::proptest! {
    #[test]
    fn a_rendered_golden_reads_back_as_its_cases(
        texts in proptest::collection::btree_map(
            "(static|env-a|shared|skill-a|agent)/[a-z]{1,3}/(x|y)",
            proptest::collection::vec("[ -~]{0,8}", 0..4),
            0..8,
        ),
    ) {
        let cases = texts
            .iter()
            .map(|(id, lines)| Case {
                id,
                text: lines.iter().flat_map(|line| [line.as_str(), "\n"]).collect(),
            })
            .collect::<Vec<_>>();
        for expand in [false, true] {
            let rendered = render_golden(&cases, &BTreeMap::new(), expand);
            // An editor may strip the indentation of a blank text line.
            let stripped = rendered
                .lines()
                .map(|line| if line == "  " { "\n".to_owned() } else { format!("{line}\n") })
                .collect::<String>();
            for golden in [rendered, stripped] {
                let entries = parse_golden(&golden)
                    .map_err(proptest::test_runner::TestCaseError::fail)?;
                proptest::prop_assert_eq!(entries.len(), cases.len());
                for ((id, expected), case) in entries.iter().zip(&cases) {
                    proptest::prop_assert_eq!(id, case.id);
                    proptest::prop_assert!(matches_expected(expected, &case.text), "{}", golden);
                    let full = matches!(expected, Expected::Full(_));
                    proptest::prop_assert!(full || !expand, "{} is not in full", id);
                }
            }
        }
    }
}
