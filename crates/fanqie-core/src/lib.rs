//! Pure logic shared by the future GUI and CLI.
//!
//! Nothing in this crate may open a browser or depend on Tauri. That keeps
//! chapter ordering, scheduling and audit rules testable on a plain CI runner.

pub mod agent;
pub mod audit;
pub mod catalog;
pub mod chapter;
pub mod config;
pub mod filters;
pub mod remap;
pub mod schedule;
pub mod titles;

pub use chapter::{
    chapter_title_num, cn_to_int, deduplicate_titles, extract_chapter_num, get_md_files,
    natural_sort_key, parse_chapter_file, scan_chapters, strip_chapter_prefix, strip_md_formatting,
    NaturalKey, NaturalPart, ParsedChapter, ScanResult,
};

pub use schedule::{
    chapter_publish_ts, chapter_slot_time, compute_schedule, format_ts, is_unpublished,
    item_position, parse_time_spec, queue_state, schedule_after, schedule_order_conflicts,
    schedule_repair_plan, slot_timestamp, validate_times, InvertedSlot, PlatformItem, QueueSlot,
    QueueState, RepairPlanItem, ScheduleOutcome,
};

pub use filters::{
    compress_chapter_nums, filter_chapter_nums, parse_chapter_filter, parse_chapter_spec,
    ChapterFilter,
};

pub use audit::{
    audit_chapter_positions, audit_position_counts, find_review_block, mid_gap_headline,
    order_break_line, review_block_headline, review_block_never_passes, review_block_where,
    schedule_order_warning, AuditReport, MisplacedRow, OrderBreak, RejectedRow, ReviewBlock,
    ReviewingRow, DISPLAY_PENDING, DISPLAY_PUBLISHED, DISPLAY_REVIEWING,
    DISPLAY_REVIEWING_PUBLISHED, DISPLAY_REVIEW_FAILED, MOVE_WINDOW_H, REVIEW_BLOCK_MIN,
};

pub use catalog::{
    chapter_coverage, check_platform_continuity, compute_platform_max_chapter_num,
    extract_prefix_volume_ordinal, extract_pure_volume_name, extract_volume_ordinal,
    global_position, infer_volume_names_from_dir, normalize_full_volume_name, normalize_volume_key,
    plan_volume_creation, require_full_inventory, resolve_unique_volume,
    select_next_local_chapters, volume_names_match, volume_target, NextSelection, VolumeInfo,
    MAX_VOLUME_NAME_LEN, VOLUME_INDEX_STRIDE,
};

pub use remap::{
    build_chapter_holders, compute_remap, resolve_write_plan, reviewing_in_scope, RemapEntry,
    WritePlan, WriteStep, SAFETY_MINUTES,
};

pub use titles::{
    book_title_warning, compare_book_titles, local_title_map, title_key,
    verify_content_matches_book, verify_content_matches_book_default,
};

pub use config::{
    atomic_write_bytes, atomic_write_json, copy_auth_to_state, default_config, default_data_root,
    load_config_file, migrate_legacy_store, sanitize_account_name, ConfigStore, MigrationReport,
    AUTH_COPY_BACKOFF_MS, AUTH_COPY_RETRIES, PER_DAY_MAX, PER_DAY_MIN, RENAME_BACKOFF_MS,
    RENAME_RETRIES,
};

pub use agent::{
    atomic_write_text, build_plan, compute_plan_id, fail_reasons, item_statuses, load_intent,
    mode_label, normalize_path, normalize_platform, now_iso, parse_plain_upload_text, plan_volumes,
    read_plain_upload_file, read_plan_file, response, sha256_bytes, sha256_file, sha256_text,
    strip_plain_body, verify_plan, verify_plan_local, write_plan, AgentError, AuditInfo, Intent,
    IntentChapter, PlainUpload, PlanLock, ScheduleInfo, ScheduleSlots, EXIT_INPUT, EXIT_INTERNAL,
    EXIT_NEEDS_AUTHOR, EXIT_OK, EXIT_UNVERIFIED, INTENT_SCHEMA, MODES, PLAN_SCHEMA,
    PLAN_TOOL_VERSION, RESULT_SCHEMA,
};
