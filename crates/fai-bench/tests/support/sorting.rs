//! Structural probes for sort implementations. Keep the input alive through
//! the sort so the probe also checks shared-array semantics.

use fai_bench::compiler::Source;

pub fn compare(source: &str, pattern: usize, n: usize, sort: &str, input: &[i64], sorted: &[i64]) {
    let (prefix, _) = source.split_once("public main :").unwrap();
    let program = format!(
        r#"{prefix}
let show xs = String.join "," (List.map Int.toString (Array.toList xs))
public main : Runtime -> Unit / {{ Console }}
let main rt =
  let values = generate {pattern} {n}
  let result = {sort}
  let _ = rt.console.writeLine (show result)
  rt.console.writeLine (show values)
"#
    );
    let text = String::from_utf8(Source::new(&program).run(&[]).stdout).unwrap();
    let display = |values: &[i64]| values.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    assert_eq!(text.lines().collect::<Vec<_>>(), [display(sorted), display(input)]);
}
