//! Mutually exclusive payloads sharing a return register can have unrelated headers.

use super::*;

#[test]
fn a_nested_tag_and_its_projection_retain_the_constructor_shape() {
    let (db, file) = sources(
        AllocationControl::Enabled,
        "module Producer\npublic type Token = | End | Item Int\npublic make : Int -> Result Token String\nlet make n = if n < 0 then Err \"negative\" else Ok (Item n)\n",
        "module Main\npublic read : Int -> Int\nlet read n = match Producer.make n with | Ok (Producer.Item x) -> x | _ -> 0\n",
    );
    check_nested_shape(&db, file, 1);
}

#[test]
fn a_nested_list_keeps_its_cons_layout_across_a_split_result() {
    let (db, file) = sources(
        AllocationControl::Enabled,
        "module Producer\npublic make : Int -> Result (List Int) String\nlet make n = Ok [n]\n",
        "module Main\npublic read : Int -> Int\nlet read n = match Producer.make n with | Ok (x :: _) -> x | _ -> 0\n",
    );
    check_nested_shape(&db, file, 2);
}

#[track_caller]
fn check_nested_shape(db: &FaiDatabase, file: fai_db::SourceFile, width: u32) {
    let ir = fai_rc::rc_emit(db, file, Symbol::intern("read"));
    let body = fai_core::pretty_def(&ir);
    // A single successful pattern can use the same alias for both reads.
    let (local, shape) = ir.data_shapes[0]
        .iter()
        .find(|(_, shape)| shape.immediate_tag == Some(0) && shape.boxed_tag == Some(1))
        .unwrap_or_else(|| panic!("missing nested shape: {body}"));
    assert_eq!(shape.max_fields, width);
    assert!(body.contains(&format!("(tag %{})", local.index())), "{body}");
    assert!(body.contains(&format!("(field 0 %{})", local.index())), "{body}");
}

const VALUES: &str = r#"module Producer
public type Wide =
  { a : Int, b : Int, c : Int, d : Int, e : Int, f : Int, g : Int, h : Int,
    i : Int, j : Int, k : Int, l : Int, m : Int, n : Int, o : Int, p : Int }
public type Small = { code : Int }
public type Reason = | Invalid Int
public type Problem = { reason : Reason }
public type Real = { x : Float }

public wide : Int -> Wide
let wide x =
  { a = 1, b = 2, c = 3, d = 4, e = 5, f = 6, g = 7, h = 8,
    i = 9, j = 10, k = 11, l = 12, m = 13, n = 14, o = 15, p = x }

public records : Int -> Result Wide Small
let records n = if n < 0 then Err { code = n } else Ok (wide n)

public reversed : Int -> Result Small Wide
let reversed n = if n < 0 then Ok { code = n } else Err (wide n)

public parse : Int -> Result Wide Problem
let parse n = if n < 0 then Err { reason = Invalid n } else Ok (wide n)

public real : Int -> Result Real Small
let real n = if n = 0 then Err { code = n } else Ok { x = Float.fromBits n }

public floatSlot : Int -> Real
let floatSlot n = { x = Float.fromBits n }

public keep : Result Wide Small -> Bool
let keep result = result <> Err { code = 0 }

public keepReal : Result Real Small -> Bool
let keepReal result = result <> Err { code = 0 }
"#;

const READERS: &str = r#"module Main
public records : Int -> Int
let records n =
  match Producer.records n with
  | Err e -> e.code
  | Ok r -> r.p

public reversed : Int -> Int
let reversed n =
  match Producer.reversed n with
  | Ok r -> r.code
  | Err e -> e.p

public parse : Int -> Int
let parse n =
  let result = Producer.parse n
  let value =
    match result with
    | Err e ->
      match e.reason with
      | Producer.Invalid code -> code
    | Ok r -> r.p
  if result = Producer.parse n then value else 0

public merged : Int -> Int
let merged n =
  let result = if n < 0 then Producer.records n else Producer.records (n + 1)
  match result with
  | Err e -> e.code
  | Ok r -> r.p

public bits : Int -> Int
let bits n =
  match Producer.real n with
  | Err e -> e.code
  | Ok r -> Float.toBits r.x

public constructed : Int -> Int
let constructed n =
  let result = Ok (Producer.wide n)
  match result with
  | Err e -> e.code
  | Ok r -> if Producer.keep result then r.p else -1

public constructedBits : Int -> Int
let constructedBits n =
  let result = Ok (Producer.floatSlot n)
  let retained = Producer.keepReal result
  match result with
  | Err e -> e.code
  | Ok r -> if retained then Float.toBits r.x else -1

public main : Runtime -> Unit / { Console }
let main rt =
  let wide = records 42 = 42 && reversed 73 = 73 && merged 41 = 42
  let compact = records (-7) = -7 && reversed (-9) = -9 && merged (-1) = -1
  let shared = parse 0x7fffffffffffffff = 0x7fffffffffffffff && parse (-8) = -8
  let scalar = bits 0xfff8000000000082 = 0xfff8000000000082 && bits 0 = 0
  let local = constructed 68 = 68 && constructedBits 42 = 42
  rt.console.writeLine (if wide && compact && shared && scalar && local then "ok" else "wrong")
"#;

#[track_caller]
fn check_layout(name: &str, input: i64, expected: i64) {
    let _guard = RUN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = sources(AllocationControl::Enabled, VALUES, READERS);
    let mut program = fai_driver::jit_compile(&db, file).unwrap();
    let read = program.function(Symbol::intern(name)).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    let result = rt::apply(read, &[rt::make_int(input)]);
    assert_eq!(rt::read_int(result), expected);
    rt::fai_drop(result);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

#[test]
fn compact_error_does_not_change_the_success_field_offset() {
    check_layout("records", 42, 42);
}

#[test]
fn compact_success_does_not_change_the_error_field_offset() {
    check_layout("reversed", 73, 73);
}

#[test]
fn a_local_merge_keeps_the_selected_payload_layout() {
    check_layout("merged", 41, 42);
}

#[test]
fn a_retained_result_keeps_its_wide_record_and_full_width_field_alive() {
    check_layout("parse", i64::MAX, i64::MAX);
}

#[test]
fn a_uniform_error_field_does_not_hide_a_raw_success_slot() {
    check_layout("bits", i64::MIN, i64::MIN);
}

#[test]
fn a_typed_source_keeps_its_extended_header_through_a_local_constructor() {
    check_layout("constructed", 42, 42);
}

#[test]
fn a_local_constructor_preserves_the_typed_sources_raw_float_slot() {
    check_layout("constructedBits", 42, 42);
}

#[test]
fn serialized_results_keep_each_arms_header_and_scalar_bitmap() {
    let (db, file) = sources(AllocationControl::Enabled, VALUES, READERS);
    check_worker(&db, file);
}

#[test]
fn native_results_keep_each_arms_header_and_scalar_bitmap() {
    let (db, file) = sources(AllocationControl::Enabled, VALUES, READERS);
    check_native(&db, file);
}
