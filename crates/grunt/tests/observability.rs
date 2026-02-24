//! Observability event tests.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tempfile::tempdir;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::prelude::*;
use tracing_subscriber::registry::LookupSpan;

use grunt::Grunt;

#[derive(Clone, Default)]
struct MetricCapture {
    build_events: Arc<AtomicUsize>,
}

impl MetricCapture {
    fn build_count(&self) -> usize {
        self.build_events.load(Ordering::Relaxed)
    }
}

impl<S> Layer<S> for MetricCapture
where
    S: Subscriber + for<'span> LookupSpan<'span>,
{
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut visitor = MessageVisitor::default();
        event.record(&mut visitor);
        if visitor.message.as_deref() == Some("grunt.build.duration_ms") {
            self.build_events.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[derive(Default)]
struct MessageVisitor {
    message: Option<String>,
}

impl Visit for MessageVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = Some(value.to_owned());
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = Some(format!("{value:?}").trim_matches('"').to_owned());
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn emits_build_duration_event() {
    let capture = MetricCapture::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    let _guard = tracing::subscriber::set_default(subscriber);

    let root = tempdir().expect("tempdir");
    let grunt = Grunt::new(common::test_config(root.path().to_path_buf()))
        .await
        .expect("new grunt");
    let source = common::script(
        r#"
#[grunt_guest::main]
fn execute() -> Result<(), String> {
    Ok(())
}
"#,
    );
    let _ = grunt.prepare(source).await.expect("prepare");

    assert!(capture.build_count() >= 1);
}
