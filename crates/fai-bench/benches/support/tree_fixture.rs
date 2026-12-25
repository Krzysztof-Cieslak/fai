//! Untimed cross-language validation of the matched binary-tree fixture.

use fai_bench::compiler::Source;
use fai_bench::tree_lookup::{self as tree, BinaryTree};

/// Compare the entire tree shape, hits, misses and weighted checksum before timing.
#[track_caller]
pub fn validate(count: i64) {
    let reference = BinaryTree::build(count);
    let expected_height = u64::BITS - (count as u64).leading_zeros();
    assert_eq!(reference.dimensions(), (count as usize, expected_height as usize));
    let shape = reference.shape().iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    let answers = (-1..=count * 2)
        .map(|k| reference.find(k).map_or_else(|| "none".to_owned(), |v| v.to_string()))
        .collect::<Vec<_>>()
        .join(",");
    let expected = [format!("{count},{expected_height}"), shape, answers];
    let source = tree::fai_source();
    let (prefix, _) = source.split_once("public main :").unwrap();
    let program = format!(
        r#"{prefix}
public main : Runtime -> Unit / {{ Console }}
let main rt =
  let tree = make {count}
  let describe key =
    match answer tree key with
    | None -> "none"
    | Some value -> Int.toString value
  let _ = rt.console.writeLine (Int.toString (count tree) ++ "," ++ Int.toString (height tree))
  let _ = rt.console.writeLine (String.join "," (List.map Int.toString (shape tree)))
  let _ = rt.console.writeLine (String.join "," (List.map describe (List.range (-1) {end})))
  rt.console.writeLine (Int.toString (probe tree {queries}))
"#,
        end = count * 2 + 1,
        queries = count * 2 + 2
    );
    let text = String::from_utf8(Source::new(&program).run(&[]).stdout).unwrap();
    let mut lines = text.lines().collect::<Vec<_>>();
    assert_eq!(lines.pop().unwrap(), reference.checksum(count * 2 + 2).to_string());
    assert_eq!(lines, expected);
    if let Some(binary) = fai_bench::ocaml::tree_baseline() {
        let output = std::process::Command::new(binary)
            .args(["describe", &count.to_string()])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let text = String::from_utf8(output.stdout).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines, expected);
    }
}
