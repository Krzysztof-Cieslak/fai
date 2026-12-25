//! The installed client reads compiler codes from the public catalogue.

use std::collections::BTreeSet;

use fai_diagnostics::DiagnosticCode;

const CATALOG: &str = include_str!("../../../docs/ERROR_CODES.md");

#[test]
fn catalogue_entries_are_ordered_unique_and_complete() {
    let mut previous = "";
    let mut phase = "";
    let mut lines = CATALOG.lines();
    while let Some(line) = lines.next() {
        if let Some(range) = line.strip_prefix("## ") {
            phase = range.split_once("xxx — ").unwrap().0;
            assert_eq!(phase.len(), 4);
        } else if let Some(heading) = line.strip_prefix("### ") {
            let (code, title) = heading.split_once(" — ").unwrap();
            assert!(DiagnosticCode::new(code).has_valid_format(), "{code}");
            assert!(code.starts_with(phase) && !phase.is_empty(), "{code} outside {phase}");
            assert!(code > previous, "duplicate or unordered code: {code}");
            assert!(!title.trim().is_empty(), "missing title for {code}");
            previous = code;
            assert_eq!(lines.next(), Some(""));
            assert!(
                matches!(lines.next(), Some("**Severity:** error" | "**Severity:** warning")),
                "missing severity for {code}"
            );
            assert_eq!(lines.next(), Some(""));
            assert!(
                lines.next().is_some_and(|text| !text.trim().is_empty() && !text.starts_with('#')),
                "missing explanation for {code}"
            );
        }
    }
    assert!(!previous.is_empty());
}

#[test]
fn native_codes_have_their_exact_public_description() {
    let mut codes = BTreeSet::new();
    for info in fai_driver::CODES.iter().chain(fai_package::CODES) {
        assert!(info.code.as_str().starts_with("FAI0"));
        assert!(codes.insert(info.code.as_str()), "duplicate {}", info.code);
        let entry = format!(
            "### {} — {}\n\n**Severity:** {}\n\n{}\n",
            info.code,
            info.title,
            info.default_severity.as_str(),
            info.explanation.trim(),
        );
        assert!(CATALOG.contains(&entry), "incorrect entry for {}", info.code);
    }
    let documented = CATALOG
        .lines()
        .filter_map(|line| line.strip_prefix("### ")?.split_once(" — "))
        .map(|(code, _)| code)
        .filter(|code| code.starts_with("FAI0"))
        .collect::<BTreeSet<_>>();
    assert_eq!(codes, documented);
}
