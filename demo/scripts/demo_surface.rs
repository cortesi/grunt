/// Structured event shape scripts can use when formatting lines.
pub struct EventLine {
    /// Canonical host label.
    pub label: String,
    /// Monotonic ticket number.
    pub ticket: u64,
}

impl EventLine {
    /// Build a new event descriptor from script-visible host data.
    pub fn new(label: String, ticket: u64) -> Self {
        Self { label, ticket }
    }
}

/// Normalize host labels into a stable lowercase slug.
pub fn canonicalize_label(raw: &str) -> String {
    raw.trim().to_lowercase().replace(' ', "-")
}

#[doc(hidden)]
pub fn format_ticket(ticket: u64) -> String {
    let mut buf = itoa::Buffer::new();
    format!("ticket-{}", buf.format(ticket))
}

/// Format an event line from a structured event descriptor.
pub fn format_event(event: &EventLine) -> String {
    format!("{}::{}", event.label, format_ticket(event.ticket))
}
