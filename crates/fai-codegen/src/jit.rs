//! In-process JIT execution via `cranelift-jit`.
//!
//! [`jit_run`] compiles a set of lowered definitions into one JIT module,
//! resolves runtime symbols by address, then runs the entry definition's `main`
//! through the runtime and returns its exit code. The reachable set (including
//! prelude definitions) is computed by the driver.

use cranelift_codegen::Context;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{FuncId, Linkage, Module, ModuleReloc, default_libcall_names};
use fai_core::ir::{FnAbi, LoweredDef};
use fai_resolve::DefId;
use fai_runtime as rt;
use rayon::prelude::*;

use crate::emit::{Bce, build_def, closure_symbol};

/// Registers every runtime symbol the generated code may reference.
fn register_runtime(builder: &mut JITBuilder) {
    macro_rules! sym {
        ($name:literal, $ptr:expr) => {
            builder.symbol($name, $ptr as *const u8);
        };
    }
    sym!("fai_dup", rt::fai_dup);
    sym!("fai_drop", rt::fai_drop);
    sym!("fai_free", rt::fai_free);
    sym!("fai_drop_dead", rt::fai_drop_dead);
    sym!("fai_box_int", rt::fai_box_int);
    sym!("fai_int_add", rt::fai_int_add);
    sym!("fai_int_sub", rt::fai_int_sub);
    sym!("fai_int_mul", rt::fai_int_mul);
    sym!("fai_int_div", rt::fai_int_div);
    sym!("fai_int_rem", rt::fai_int_rem);
    sym!("fai_int_and", rt::fai_int_and);
    sym!("fai_int_or", rt::fai_int_or);
    sym!("fai_int_xor", rt::fai_int_xor);
    sym!("fai_int_shl", rt::fai_int_shl);
    sym!("fai_int_shr", rt::fai_int_shr);
    sym!("fai_int_shr_logical", rt::fai_int_shr_logical);
    sym!("fai_int_complement", rt::fai_int_complement);
    sym!("fai_int_lt", rt::fai_int_lt);
    sym!("fai_int_le", rt::fai_int_le);
    sym!("fai_int_gt", rt::fai_int_gt);
    sym!("fai_int_ge", rt::fai_int_ge);
    sym!("fai_box_float", rt::fai_box_float);
    sym!("fai_float_add", rt::fai_float_add);
    sym!("fai_float_sub", rt::fai_float_sub);
    sym!("fai_float_neg", rt::fai_float_neg);
    sym!("fai_float_mul", rt::fai_float_mul);
    sym!("fai_float_div", rt::fai_float_div);
    sym!("fai_float_lt", rt::fai_float_lt);
    sym!("fai_float_le", rt::fai_float_le);
    sym!("fai_float_gt", rt::fai_float_gt);
    sym!("fai_float_ge", rt::fai_float_ge);
    sym!("fai_sqrt", rt::fai_sqrt);
    sym!("fai_float_from_bits", rt::fai_float_from_bits);
    sym!("fai_float_to_bits", rt::fai_float_to_bits);
    sym!("fai_int_to_float", rt::fai_int_to_float);
    sym!("fai_float_to_int", rt::fai_float_to_int);
    sym!("fai_float_to_string", rt::fai_float_to_string);
    sym!("fai_float_compare_bits", rt::fai_float_compare_bits);
    sym!("fai_char_to_string", rt::fai_char_to_string);
    sym!("fai_char_to_code", rt::fai_char_to_code);
    sym!("fai_char_from_code", rt::fai_char_from_code);
    sym!("fai_is_valid_char_code", rt::fai_is_valid_char_code);
    sym!("fai_compare", rt::fai_compare);
    sym!("fai_compare_borrowed", rt::fai_compare_borrowed);
    sym!("fai_hash", rt::fai_hash);
    sym!("fai_hash_borrowed", rt::fai_hash_borrowed);
    sym!("fai_equal", rt::fai_equal);
    sym!("fai_equal_borrowed", rt::fai_equal_borrowed);
    sym!("fai_make_data", rt::fai_make_data);
    sym!("fai_make_compact1", rt::fai_make_compact1);
    sym!("fai_make_compact2", rt::fai_make_compact2);
    sym!("fai_make_compact3", rt::fai_make_compact3);
    sym!("fai_make_compact4", rt::fai_make_compact4);
    sym!("fai_make_data_scalar", rt::fai_make_data_scalar);
    sym!("fai_niche_a_to_std", rt::fai_niche_a_to_std);
    sym!("fai_std_to_niche_a", rt::fai_std_to_niche_a);
    sym!("fai_niche_b_to_std", rt::fai_niche_b_to_std);
    sym!("fai_std_to_niche_b", rt::fai_std_to_niche_b);
    sym!("fai_drop_reuse", rt::fai_drop_reuse);
    sym!("fai_take_fields", rt::fai_take_fields);
    sym!("fai_reset_fields", rt::fai_reset_fields);
    sym!("fai_reuse", rt::fai_reuse);
    sym!("fai_reuse_compact1", rt::fai_reuse_compact1);
    sym!("fai_reuse_compact2", rt::fai_reuse_compact2);
    sym!("fai_reuse_compact3", rt::fai_reuse_compact3);
    sym!("fai_reuse_compact4", rt::fai_reuse_compact4);
    sym!("fai_reuse_scalar", rt::fai_reuse_scalar);
    sym!("fai_free_reuse", rt::fai_free_reuse);
    sym!("fai_data_tag", rt::fai_data_tag);
    sym!("fai_data_field", rt::fai_data_field);
    sym!("fai_data_peek", rt::fai_data_peek);
    sym!("fai_string_concat", rt::fai_string_concat);
    sym!("fai_string_append_int", rt::fai_string_append_int);
    sym!("fai_string_append_int_raw", rt::fai_string_append_int_raw);
    sym!("fai_format_int_in_slot", rt::fai_format_int_in_slot);
    sym!("fai_int_to_string", rt::fai_int_to_string);
    sym!("fai_int_to_string_raw", rt::fai_int_to_string_raw);
    sym!("fai_string_length", rt::fai_string_length);
    sym!("fai_string_length_borrowed", rt::fai_string_length_borrowed);
    sym!("fai_string_byte_at", rt::fai_string_byte_at);
    sym!("fai_string_byte_at_borrowed", rt::fai_string_byte_at_borrowed);
    sym!("fai_string_byte_end", rt::fai_string_byte_end);
    sym!("fai_string_byte_end_borrowed", rt::fai_string_byte_end_borrowed);
    sym!("fai_string_byte_end_raw", rt::fai_string_byte_end_raw);
    sym!("fai_string_contains_borrowed", rt::fai_string_contains_borrowed);
    sym!("fai_to_upper", rt::fai_to_upper);
    sym!("fai_to_upper_borrowed", rt::fai_to_upper_borrowed);
    sym!("fai_to_lower", rt::fai_to_lower);
    sym!("fai_to_lower_borrowed", rt::fai_to_lower_borrowed);
    sym!("fai_trim", rt::fai_trim);
    sym!("fai_trim_borrowed", rt::fai_trim_borrowed);
    sym!("fai_string_contains", rt::fai_string_contains);
    sym!("fai_string_find", rt::fai_string_find);
    sym!("fai_string_find_borrowed", rt::fai_string_find_borrowed);
    sym!("fai_string_bytes_all", rt::fai_string_bytes_all);
    sym!("fai_string_bytes_all_borrowed", rt::fai_string_bytes_all_borrowed);
    sym!("fai_string_bytes_all_raw", rt::fai_string_bytes_all_raw);
    sym!("fai_string_bytes_all_table", rt::fai_string_bytes_all_table);
    sym!("fai_string_split", rt::fai_string_split);
    sym!("fai_string_split_borrowed", rt::fai_string_split_borrowed);
    sym!("fai_string_join", rt::fai_string_join);
    sym!("fai_string_join_borrowed", rt::fai_string_join_borrowed);
    sym!("fai_array_split", rt::fai_array_split);
    sym!("fai_array_split_borrowed", rt::fai_array_split_borrowed);
    sym!("fai_array_join", rt::fai_array_join);
    sym!("fai_array_join_borrowed", rt::fai_array_join_borrowed);
    sym!("fai_bytes_length", rt::fai_bytes_length);
    sym!("fai_bytes_length_borrowed", rt::fai_bytes_length_borrowed);
    sym!("fai_bytes_find", rt::fai_bytes_find);
    sym!("fai_bytes_find_borrowed", rt::fai_bytes_find_borrowed);
    sym!("fai_bytes_find_raw", rt::fai_bytes_find_raw);
    sym!("fai_bytes_find_utf8", rt::fai_bytes_find_utf8);
    sym!("fai_bytes_find_utf8_borrowed", rt::fai_bytes_find_utf8_borrowed);
    sym!("fai_bytes_find_utf8_raw", rt::fai_bytes_find_utf8_raw);
    sym!("fai_bytes_get", rt::fai_bytes_get);
    sym!("fai_bytes_get_borrowed", rt::fai_bytes_get_borrowed);
    sym!("fai_bytes_index_panic", rt::fai_bytes_index_panic);
    sym!("fai_bytes_concat", rt::fai_bytes_concat);
    sym!("fai_bytes_concat_many", rt::fai_bytes_concat_many);
    sym!("fai_bytes_span", rt::fai_bytes_span);
    sym!("fai_bytes_span_borrowed", rt::fai_bytes_span_borrowed);
    sym!("fai_bytes_span_raw", rt::fai_bytes_span_raw);
    sym!("fai_bytes_span_table", rt::fai_bytes_span_table);
    sym!("fai_bytes_slice", rt::fai_bytes_slice);
    sym!("fai_bytes_slice_raw", rt::fai_bytes_slice_raw);
    sym!("fai_bytes_slice_raw_borrowed", rt::fai_bytes_slice_raw_borrowed);
    sym!("fai_bytes_from_list", rt::fai_bytes_from_list);
    sym!("fai_bytes_to_list", rt::fai_bytes_to_list);
    sym!("fai_bytes_from_string", rt::fai_bytes_from_string);
    sym!("fai_bytes_to_string", rt::fai_bytes_to_string);
    sym!("fai_bytes_is_utf8", rt::fai_bytes_is_utf8);
    sym!("fai_bytes_is_utf8_borrowed", rt::fai_bytes_is_utf8_borrowed);
    sym!("fai_string_substring", rt::fai_string_substring);
    sym!("fai_string_take", rt::fai_string_take);
    sym!("fai_string_drop", rt::fai_string_drop);
    sym!("fai_string_substring_raw", rt::fai_string_substring_raw);
    sym!("fai_string_take_raw", rt::fai_string_take_raw);
    sym!("fai_string_drop_raw", rt::fai_string_drop_raw);
    sym!("fai_not", rt::fai_not);
    sym!("fai_console_write_line", rt::fai_console_write_line);
    sym!("fai_console_write", rt::fai_console_write);
    sym!("fai_console_write_error", rt::fai_console_write_error);
    sym!("fai_console_read_line", rt::fai_console_read_line);
    sym!("fai_clock_now", rt::fai_clock_now);
    sym!("fai_clock_local_offset", rt::fai_clock_local_offset);
    sym!("fai_sleep", rt::fai_sleep);
    sym!("fai_random_next_int", rt::fai_random_next_int);
    sym!("fai_file_read", rt::fai_file_read);
    sym!("fai_file_write", rt::fai_file_write);
    sym!("fai_file_open_read", rt::fai_file_open_read);
    sym!("fai_file_open_write", rt::fai_file_open_write);
    sym!("fai_file_open_append", rt::fai_file_open_append);
    sym!("fai_file_read_chunk", rt::fai_file_read_chunk);
    sym!("fai_file_write_chunk", rt::fai_file_write_chunk);
    sym!("fai_file_close_reader", rt::fai_file_close_reader);
    sym!("fai_file_close_writer", rt::fai_file_close_writer);
    sym!("fai_file_open_writer", rt::fai_file_open_writer);
    sym!("fai_file_read_bytes", rt::fai_file_read_bytes);
    sym!("fai_file_write_bytes", rt::fai_file_write_bytes);
    sym!("fai_file_flush", rt::fai_file_flush);
    sym!("fai_file_sync", rt::fai_file_sync);
    sym!("fai_file_seek", rt::fai_file_seek);
    sym!("fai_fs_location", rt::fai_fs_location);
    sym!("fai_fs_metadata", rt::fai_fs_metadata);
    sym!("fai_fs_mutate", rt::fai_fs_mutate);
    sym!("fai_fs_same_file", rt::fai_fs_same_file);
    sym!("fai_fs_open_directory", rt::fai_fs_open_directory);
    sym!("fai_fs_next_directory", rt::fai_fs_next_directory);
    sym!("fai_fs_close_directory", rt::fai_fs_close_directory);
    sym!("fai_fs_temp_create", rt::fai_fs_temp_create);
    sym!("fai_fs_temp_path", rt::fai_fs_temp_path);
    sym!("fai_fs_temp_writer", rt::fai_fs_temp_writer);
    sym!("fai_fs_temp_close", rt::fai_fs_temp_close);
    sym!("fai_fs_temp_persist", rt::fai_fs_temp_persist);
    sym!("fai_env_get", rt::fai_env_get);
    sym!("fai_env_args", rt::fai_env_args);
    sym!("fai_record_update", rt::fai_record_update);
    sym!("fai_array_with_capacity", rt::fai_array_with_capacity);
    sym!("fai_array_repeat", rt::fai_array_repeat);
    sym!("fai_allocation_size_panic", rt::fai_allocation_size_panic);
    sym!("fai_alloc_array", rt::fai_alloc_array);
    sym!("fai_pool_heads", rt::fai_pool_heads);
    sym!("fai_note_alloc", rt::fai_note_alloc);
    sym!("fai_note_free", rt::fai_note_free);
    sym!("fai_benchmark_begin", rt::fai_benchmark_begin);
    sym!("fai_benchmark_end", rt::fai_benchmark_end);
    sym!("fai_array_length", rt::fai_array_length);
    sym!("fai_array_length_borrowed", rt::fai_array_length_borrowed);
    sym!("fai_array_get", rt::fai_array_get);
    sym!("fai_array_get_borrowed", rt::fai_array_get_borrowed);
    sym!("fai_array_peek", rt::fai_array_peek);
    sym!("fai_list_reverse_prefix", rt::fai_list_reverse_prefix);
    sym!("fai_array_set", rt::fai_array_set);
    sym!("fai_array_unique", rt::fai_array_unique);
    sym!("fai_array_take", rt::fai_array_take);
    sym!("fai_array_put", rt::fai_array_put);
    sym!("fai_array_push", rt::fai_array_push);
    sym!("fai_array_index_panic", rt::fai_array_index_panic);
    sym!("fai_bce_unsound_panic", rt::fai_bce_unsound_panic);
    sym!("fai_apply_one", rt::fai_apply_one);
    sym!("fai_apply_n", rt::fai_apply_n);
    sym!("fai_make_closure", rt::fai_make_closure);
    sym!("fai_run_main", rt::fai_run_main);
    sym!("fai_run_main_concurrent", rt::fai_run_main_concurrent);
    // Marshalling glue for user `foreign` calls.
    sym!("fai_marshal_int", rt::fai_marshal_int);
    sym!("fai_marshal_float", rt::fai_marshal_float);
    sym!("fai_marshal_bool", rt::fai_marshal_bool);
    sym!("fai_marshal_string_ptr", rt::fai_marshal_string_ptr);
    sym!("fai_marshal_string_len", rt::fai_marshal_string_len);
    sym!("fai_marshal_bool_result", rt::fai_marshal_bool_result);
    sym!("fai_marshal_string_result", rt::fai_marshal_string_result);
    // The concurrency scheduler primitives (the `Concurrency` capability).
    sym!("fai_scope", rt::fai_scope);
    sym!("fai_spawn", rt::fai_spawn);
    sym!("fai_await", rt::fai_await);
    sym!("fai_cancel", rt::fai_cancel);
    sym!("fai_channel", rt::fai_channel);
    sym!("fai_send", rt::fai_send);
    sym!("fai_recv", rt::fai_recv);
    sym!("fai_close", rt::fai_close);
    sym!("fai_block_on", rt::fai_block_on);
    sym!("fai_mark_shared", rt::fai_mark_shared);
    // The network reactor primitives (the `Net` capability).
    sym!("fai_net_listen", rt::fai_net_listen);
    sym!("fai_net_local_port", rt::fai_net_local_port);
    sym!("fai_net_accept", rt::fai_net_accept);
    sym!("fai_net_connect", rt::fai_net_connect);
    sym!("fai_net_send", rt::fai_net_send);
    sym!("fai_net_send_many", rt::fai_net_send_many);
    sym!("fai_net_recv", rt::fai_net_recv);
    sym!("fai_net_close", rt::fai_net_close);
    sym!("fai_udp_bind", rt::fai_udp_bind);
    sym!("fai_udp_local_port", rt::fai_udp_local_port);
    sym!("fai_udp_send", rt::fai_udp_send);
    sym!("fai_udp_recv", rt::fai_udp_recv);
    sym!("fai_udp_close", rt::fai_udp_close);
    sym!("fai_tls_client", rt::fai_tls_client);
    sym!("fai_tls_client_with_roots", rt::fai_tls_client_with_roots);
    sym!("fai_tls_server", rt::fai_tls_server);
    sym!("fai_tls_feed_incoming", rt::fai_tls_feed_incoming);
    sym!("fai_tls_take_outgoing", rt::fai_tls_take_outgoing);
    sym!("fai_tls_read_plaintext", rt::fai_tls_read_plaintext);
    sym!("fai_tls_write_plaintext", rt::fai_tls_write_plaintext);
    sym!("fai_tls_state", rt::fai_tls_state);
    sym!("fai_tls_close", rt::fai_tls_close);
    sym!("fai_crypto_sha256", rt::fai_crypto_sha256);
    sym!("fai_crypto_hmac_sha256", rt::fai_crypto_hmac_sha256);
    sym!("fai_crypto_pbkdf2_sha256", rt::fai_crypto_pbkdf2_sha256);
    sym!("fai_crypto_equal", rt::fai_crypto_equal);
    sym!("fai_crypto_scram_password", rt::fai_crypto_scram_password);
    sym!("fai_crypto_random", rt::fai_crypto_random);
    sym!("fai_terminal_open", rt::fai_terminal_open);
    sym!("fai_process_start", rt::fai_process_start);
    sym!("fai_process_next", rt::fai_process_next);
    sym!("fai_process_write", rt::fai_process_write);
    sym!("fai_process_end_input", rt::fai_process_end_input);
    sym!("fai_process_stop", rt::fai_process_stop);
    sym!("fai_process_status", rt::fai_process_status);
    sym!("fai_process_close", rt::fai_process_close);
    sym!("fai_terminal_close", rt::fai_terminal_close);
    sym!("fai_terminal_poll", rt::fai_terminal_poll);
    sym!("fai_terminal_write", rt::fai_terminal_write);
    sym!("fai_terminal_size", rt::fai_terminal_size);
    sym!("fai_text_graphemes", rt::fai_text_graphemes);
    sym!("fai_text_width", rt::fai_text_width);
    sym!("fai_path_operation", rt::fai_path_operation);
    sym!("fai_path_components", rt::fai_path_components);
    sym!("fai_regex_compile", rt::fai_regex_compile);
    sym!("fai_regex_find_text", rt::fai_regex_find_text);
    sym!("fai_regex_find_bytes", rt::fai_regex_find_bytes);
    sym!("fai_regex_test_text", rt::fai_regex_test_text);
    sym!("fai_regex_test_bytes", rt::fai_regex_test_bytes);
    sym!("fai_regex_names", rt::fai_regex_names);
    sym!("fai_regex_byte_index", rt::fai_regex_byte_index);
    sym!("fai_regex_slice", rt::fai_regex_slice);
    sym!("fai_regex_slice_borrowed", rt::fai_regex_slice_borrowed);
    sym!("fai_regex_slice_parts", rt::fai_regex_slice_parts);
    sym!("fai_regex_slice_parts_borrowed", rt::fai_regex_slice_parts_borrowed);
    sym!("fai_regex_escape", rt::fai_regex_escape);
    sym!("fai_compression_create", rt::fai_compression_create);
    sym!("fai_compression_step", rt::fai_compression_step);
    sym!("fai_text_pairs_from_list", rt::fai_text_pairs_from_list);
    sym!("fai_text_pairs_from_ranges", rt::fai_text_pairs_from_ranges);
    sym!("fai_text_pairs_from_ranges_parts", rt::fai_text_pairs_from_ranges_parts);
    sym!("fai_text_pairs_to_list", rt::fai_text_pairs_to_list);
    sym!("fai_text_pairs_get", rt::fai_text_pairs_get);
    sym!("fai_text_pairs_get_borrowed", rt::fai_text_pairs_get_borrowed);
    sym!("fai_text_pairs_get_all", rt::fai_text_pairs_get_all);
    sym!("fai_text_pairs_get_all_borrowed", rt::fai_text_pairs_get_all_borrowed);
    sym!("fai_text_pairs_is_empty", rt::fai_text_pairs_is_empty);
    sym!("fai_text_pairs_is_empty_borrowed", rt::fai_text_pairs_is_empty_borrowed);
    sym!("fai_text_pairs_render_list", rt::fai_text_pairs_render_list);
    sym!("fai_text_pairs_render_list_borrowed", rt::fai_text_pairs_render_list_borrowed);
    sym!("fai_text_pairs_render_rows", rt::fai_text_pairs_render_rows);
    sym!("fai_text_pairs_render_rows_borrowed", rt::fai_text_pairs_render_rows_borrowed);
    sym!("fai_cleanup", rt::fai_cleanup);
    sym!("fai_net_peer", rt::fai_net_peer);
    sym!("fai_tls_server_endpoint", rt::fai_tls_server_endpoint);
    sym!("fai_sqlite_open", rt::fai_sqlite_open);
    sym!("fai_sqlite_close", rt::fai_sqlite_close);
    sym!("fai_sqlite_execute", rt::fai_sqlite_execute);
    sym!("fai_sqlite_query", rt::fai_sqlite_query);
    sym!("fai_sqlite_columns", rt::fai_sqlite_columns);
    sym!("fai_sqlite_next", rt::fai_sqlite_next);
    sym!("fai_sqlite_finish", rt::fai_sqlite_finish);
    sym!("fai_sqlite_begin", rt::fai_sqlite_begin);
    sym!("fai_sqlite_commit", rt::fai_sqlite_commit);
    sym!("fai_sqlite_rollback", rt::fai_sqlite_rollback);
    builder.symbol("FAI_NONE_VALUE", (&raw const rt::FAI_NONE_VALUE).cast());
    builder.symbol("FAI_STRING_DESC", (&raw const rt::FAI_STRING_DESC).cast());
    builder.symbol("FAI_ASCII_STRING_DESC", (&raw const rt::FAI_ASCII_STRING_DESC).cast());
    builder.symbol("FAI_INT_DESC", (&raw const rt::FAI_INT_DESC).cast());
    builder.symbol("FAI_INT_SUB_CLOSURE", (&raw const rt::FAI_INT_SUB_CLOSURE).cast());
    builder.symbol("FAI_CLOSURE_DESC", (&raw const rt::FAI_CLOSURE_DESC).cast());
    builder.symbol("FAI_STACK_CLOSURE_DESC", (&raw const rt::FAI_STACK_CLOSURE_DESC).cast());
    builder.symbol("FAI_PAP_DESC", (&raw const rt::FAI_PAP_DESC).cast());
    builder.symbol("FAI_TEXT_PAIRS_DESC", (&raw const rt::FAI_TEXT_PAIRS_DESC).cast());
    builder.symbol("FAI_STACK_PAP_DESC", (&raw const rt::FAI_STACK_PAP_DESC).cast());
    builder.symbol("FAI_FLOAT_DESC", (&raw const rt::FAI_FLOAT_DESC).cast());
    builder.symbol("FAI_DATA_DESC", (&raw const rt::FAI_DATA_DESC).cast());
    builder.symbol("FAI_ARRAY_DESC", (&raw const rt::FAI_ARRAY_DESC).cast());
    builder.symbol("FAI_FLOAT_ARRAY_DESC", (&raw const rt::FAI_FLOAT_ARRAY_DESC).cast());
    builder.symbol("FAI_BYTES_DESC", (&raw const rt::FAI_BYTES_DESC).cast());
}

/// A fallback resolver for symbols not registered by [`register_runtime`] — the
/// user `foreign` symbols, looked up in dynamically loaded libraries by the
/// driver. Owns the loaded library handles, so they stay alive as long as the
/// module that may call into them.
pub type ForeignLookup = Box<dyn Fn(&str) -> Option<*const u8> + Send>;

fn jit_module(foreign_lookup: Option<ForeignLookup>) -> JITModule {
    let mut flags = settings::builder();
    flags.set("use_colocated_libcalls", "false").expect("flag");
    flags.set("is_pic", "false").expect("flag");
    // Optimize generated code (inlining, better register allocation, redundant
    // load/store elimination) at a modest compile-time cost. Cranelift's
    // optimizations are value-preserving, so this stays correctness-neutral.
    flags.set("opt_level", "speed").expect("flag");
    // Match delivered objects' stable instruction-fetch alignment.
    flags.set("log2_min_function_alignment", "6").expect("flag");
    let isa_builder = cranelift_native::builder().expect("host machine is supported");
    let isa = isa_builder.finish(settings::Flags::new(flags)).expect("isa");
    let mut builder = JITBuilder::with_isa(isa, default_libcall_names());
    register_runtime(&mut builder);
    // A user `foreign` symbol is resolved from the loaded native libraries (kept
    // alive by the closure, which the module owns).
    if let Some(lookup) = foreign_lookup {
        builder.symbol_lookup_fn(lookup);
    }
    JITModule::new(builder)
}

/// Compiles every definition into `module`: builds each function's IR serially
/// (it mutates the module — declaring callees, runtime imports, and string data),
/// then code-generates the function bodies **in parallel** (each
/// `Context::compile` — the expensive legalize/register-allocate/encode step —
/// needs only the shared, read-only ISA), and finally registers the machine code
/// serially. This is the split `Module::define_function` performs internally,
/// with the costly middle step spread across a rayon pool.
fn compile_module(
    module: &mut JITModule,
    defs: &[LoweredDef],
    namer: &dyn Fn(DefId) -> String,
    arity_of: &dyn Fn(DefId) -> usize,
    signature_of: &dyn Fn(DefId) -> FnAbi,
    borrows_of: &dyn Fn(DefId) -> Vec<bool>,
    bce: &Bce,
) {
    let mut jobs: Vec<(FuncId, Context)> = Vec::new();
    for def in defs {
        build_def(module, def, namer, arity_of, signature_of, borrows_of, bce, &mut jobs);
        // A token-taking specialized entry, when the definition carries one (the
        // driver clears it on definitions no reachable caller forwards to, so this
        // emits a reuse entry only where it is actually used).
        crate::emit::build_reuse_object(
            module,
            def,
            namer,
            arity_of,
            signature_of,
            borrows_of,
            bce,
            &mut jobs,
        );
    }

    // Code-generate each function in parallel; only the read-only ISA is shared.
    {
        let isa = module.isa();
        jobs.par_iter_mut().for_each(|(_, ctx)| {
            ctx.compile(isa, &mut ControlPlane::default()).expect("compile function");
        });
    }

    // Register the compiled machine code into the module (serial — mutates it).
    for (id, ctx) in &jobs {
        let compiled = ctx.compiled_code().expect("function was compiled");
        let alignment = compiled.buffer.alignment as u64;
        let relocs: Vec<ModuleReloc> = compiled
            .buffer
            .relocs()
            .iter()
            .map(|reloc| ModuleReloc::from_mach_reloc(reloc, &ctx.func, *id))
            .collect();
        module
            .define_function_bytes(*id, alignment, compiled.code_buffer(), &relocs)
            .expect("define function bytes");
    }
}

/// A compiled, finalized JIT image kept alive so its code can be called by
/// address. Used to run contracts: build once from the reachable definitions,
/// then fetch each contract's static-closure pointer and apply it via the
/// runtime's `fai_apply_n`.
pub struct JitProgram {
    module: JITModule,
}

impl JitProgram {
    /// Compiles and finalizes `defs` into one JIT image.
    #[must_use]
    pub fn compile(
        defs: &[LoweredDef],
        namer: &dyn Fn(DefId) -> String,
        arity_of: &dyn Fn(DefId) -> usize,
        signature_of: &dyn Fn(DefId) -> FnAbi,
        borrows_of: &dyn Fn(DefId) -> Vec<bool>,
        bce: &Bce,
    ) -> JitProgram {
        Self::compile_with_foreign(defs, namer, arity_of, signature_of, borrows_of, bce, None)
    }

    /// Compiles an isolated entry set with optional user-native symbol lookup.
    #[must_use]
    pub fn compile_with_foreign(
        defs: &[LoweredDef],
        namer: &dyn Fn(DefId) -> String,
        arity_of: &dyn Fn(DefId) -> usize,
        signature_of: &dyn Fn(DefId) -> FnAbi,
        borrows_of: &dyn Fn(DefId) -> Vec<bool>,
        bce: &Bce,
        foreign: Option<ForeignLookup>,
    ) -> JitProgram {
        let mut module = jit_module(foreign);
        compile_module(&mut module, defs, namer, arity_of, signature_of, borrows_of, bce);
        module.finalize_definitions().expect("finalize");
        JitProgram { module }
    }

    /// The address (as an `i64` Fai value) of `def`'s static closure — the value
    /// form through which a definition is applied via `fai_apply_n`.
    #[must_use]
    pub fn closure_value(&mut self, namer: &dyn Fn(DefId) -> String, def: DefId) -> i64 {
        let id = self
            .module
            .declare_data(&closure_symbol(namer, def), Linkage::Export, true, false)
            .expect("closure data");
        let (ptr, _size) = self.module.get_finalized_data(id);
        ptr as i64
    }
}

/// Compiles `defs` and runs the entry definition's `main` against the standard
/// library's `Runtime` value binding, returning its exit code (0 on success, 70
/// on a detected leak).
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn jit_run(
    defs: &[LoweredDef],
    entry: DefId,
    runtime: DefId,
    namer: &dyn Fn(DefId) -> String,
    arity_of: &dyn Fn(DefId) -> usize,
    signature_of: &dyn Fn(DefId) -> FnAbi,
    borrows_of: &dyn Fn(DefId) -> Vec<bool>,
    bce: &Bce,
    foreign_lookup: Option<ForeignLookup>,
) -> i32 {
    let mut module = jit_module(foreign_lookup);
    compile_module(&mut module, defs, namer, arity_of, signature_of, borrows_of, bce);
    module.finalize_definitions().expect("finalize");

    let entry_id = module
        .declare_data(&closure_symbol(namer, entry), Linkage::Export, true, false)
        .expect("entry closure");
    let (entry_ptr, _size) = module.get_finalized_data(entry_id);
    let entry_value = entry_ptr as i64;

    let runtime_id = module
        .declare_data(&closure_symbol(namer, runtime), Linkage::Export, true, false)
        .expect("runtime closure");
    let (runtime_ptr, _size) = module.get_finalized_data(runtime_id);
    let runtime_value = runtime_ptr as i64;

    // A concurrent program runs `main` as the scheduler's root task (so
    // `scope`/`spawn`/`await` run inside a task); otherwise `main` runs directly.
    let code = if bce.concurrent {
        rt::run_entry_concurrent(entry_value, runtime_value)
    } else {
        rt::run_entry(entry_value, runtime_value)
    };
    // Keep the JIT image alive until execution completes, then release it.
    drop(module);
    code
}
