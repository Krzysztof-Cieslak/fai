//! Raw ABI constants available from the linked runtime archive itself.

use crate as rt;

/// The SDK probe calls this C ABI directly. Slot order is fixed for version
/// one; unsupported indices return -1. No tagged Fai values cross this ABI.
#[unsafe(no_mangle)]
pub extern "C" fn fai_runtime_layout_v1(index: i64) -> i64 {
    const WORDS: &[i64] = &[
        size_of::<rt::Value>() as i64,
        rt::FAI_UNIT,
        rt::RC_OFFSET as i64,
        rt::DESC_OFFSET as i64,
        rt::SIZE_OFFSET as i64,
        rt::IMMORTAL_RC as i64,
        rt::MT_FLAG as i64,
        rt::RC_STATE_MASK as i64,
        rt::DATA_TAG_OFFSET as i64,
        rt::DATA_FIELDS_OFFSET as i64,
        rt::COMPACT_DATA as i64,
        rt::COMPACT_TAG_SHIFT as i64,
        rt::COMPACT_FIELDS_OFFSET as i64,
        rt::COMPACT_FIELDS_SHIFT as i64,
        rt::COMPACT_SCALARS_SHIFT as i64,
        rt::STRING_LEN_OFFSET as i64,
        rt::STRING_BYTES_OFFSET as i64,
        rt::SLICE_BASE_OFFSET as i64,
        rt::SLICE_OFFSET_OFFSET as i64,
        rt::ARRAY_LEN_OFFSET as i64,
        rt::ARRAY_ELEMS_OFFSET as i64,
        rt::CLOSURE_CODE_OFFSET as i64,
        rt::CLOSURE_ARITY_OFFSET as i64,
        rt::CLOSURE_ENV_COUNT_OFFSET as i64,
        rt::CLOSURE_ENV_OFFSET as i64,
        rt::PAP_FUNC_OFFSET as i64,
        rt::PAP_NARGS_OFFSET as i64,
        rt::PAP_ARGS_OFFSET as i64,
        rt::INT_VALUE_OFFSET as i64,
        rt::FLOAT_VALUE_OFFSET as i64,
        cfg!(debug_assertions) as i64,
        rt::ALLOCATION_STATS_ENABLED as i64,
    ];
    WORDS.get(index as usize).copied().unwrap_or(-1)
}

#[cfg(test)]
mod tests {
    use super::fai_runtime_layout_v1 as word;

    #[test]
    fn high_bit_survives_the_signed_calling_convention() {
        assert_eq!(word(10), i64::MIN);
    }

    #[test]
    fn runtime_profile_comes_from_the_linked_library() {
        assert_eq!(word(30), i64::from(cfg!(debug_assertions)));
        assert_eq!(word(31), i64::from(crate::ALLOCATION_STATS_ENABLED));
    }

    #[test]
    fn unknown_slot_is_distinct_from_zero_offset() {
        assert_eq!(word(2), 0);
        assert_eq!(word(-1), -1);
        assert_eq!(word(32), -1);
    }
}
