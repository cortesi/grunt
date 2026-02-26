/// Caller metadata passed from the host into `execute`.
#[derive(Debug, Clone, grunt_guest::serde::Serialize, grunt_guest::serde::Deserialize)]
#[serde(crate = "grunt_guest::serde")]
pub struct CallerInfo {
    /// Stable caller identifier.
    pub user_id: u64,
    /// Display label for human-readable audit output.
    pub display_name: String,
}

/// Structured request payload supplied to `execute`.
#[derive(Debug, Clone, grunt_guest::serde::Serialize, grunt_guest::serde::Deserialize)]
#[serde(crate = "grunt_guest::serde")]
pub struct DemoRequest {
    /// Caller metadata for the current script invocation.
    pub caller: CallerInfo,
    /// Freeform message to include in host-recorded output.
    pub message: String,
    /// Optional tags used to annotate script output.
    pub tags: Vec<String>,
}

/// Structured event shape scripts can use when formatting lines.
#[derive(Debug, Clone, grunt_guest::serde::Serialize, grunt_guest::serde::Deserialize)]
#[serde(crate = "grunt_guest::serde")]
pub struct EventLine {
    /// Canonical host label.
    pub label: String,
    /// Monotonic ticket number.
    pub ticket: u64,
}

/// Structured response payload returned from `execute`.
#[derive(Debug, Clone, grunt_guest::serde::Serialize, grunt_guest::serde::Deserialize)]
#[serde(crate = "grunt_guest::serde")]
pub struct DemoResponse {
    /// Event descriptor generated from host data and request metadata.
    pub event: EventLine,
    /// Canonical line value rendered from `event`.
    pub line: String,
    /// Total number of lines recorded in host state.
    pub records: u32,
    /// Audit entries produced by the script.
    pub audit: Vec<String>,
}
