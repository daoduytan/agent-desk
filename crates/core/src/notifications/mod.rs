pub mod models;
pub mod preferences;
pub mod store;

pub use models::{
    DEFAULT_NOTIFICATION_LIST_LIMIT, DEFAULT_PWA_HASH_URL, MAX_NOTIFICATION_BODY_CHARS,
    MAX_NOTIFICATION_LIST_LIMIT, MAX_NOTIFICATION_SUBTITLE_CHARS, MAX_NOTIFICATION_TITLE_CHARS,
    NewNotificationInput, NotificationCategory, NotificationKind, NotificationListFilter,
    NotificationRecord, NotificationSeverity, NotificationTarget, generate_notification_id,
};
pub use preferences::{NotificationPreferences, NotificationPreferencesPatch};
pub use store::{
    MAX_NOTIFICATION_RECORDS, NOTIFICATION_PREFERENCES_KEY, NotificationDedupeWindow,
    RECURRING_NOTIFICATION_DEDUPE_TTL_MS, default_dedupe_window,
};
