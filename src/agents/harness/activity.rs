// Only public status crosses the UI boundary during non-text deltas. No
// reasoning, partial tool payload, paths or unvalidated tool names are shown.
struct Activity<'a> {
    sink: Option<&'a RunSink>,
    step: Option<lumen_proto::Step>,
    sent: Instant,
}
impl<'a> Activity<'a> {
    fn new(sink: Option<&'a RunSink>) -> Self {
        Self { sink, step: None, sent: Instant::now() }
    }
    fn finish(&mut self) {
        self.close(StepState::Ok)
    }
    fn update(&mut self, stream: &Stream) {
        let Some(sink) = self.sink else { return };
        if self.sent.elapsed() < Duration::from_millis(300) {
            return;
        }
        let label = if let Some((_, name, args)) = stream.calls.values().next_back() {
            let operation = match name.as_str() {
                "Write" => "Preparing file",
                "Edit" => "Preparing edit",
                "Bash" | "Verify" => "Preparing command",
                "show_html" | "PreviewHTML" => "Preparing preview",
                _ => "Preparing tool call",
            };
            if args.is_empty() { operation.to_owned() } else { format!("{operation} · {} bytes", args.len()) }
        } else if stream.text.is_empty() && !stream.done {
            // A provider can spend minutes streaming private deltas before the
            // first public word. Report activity without exposing any text.
            let bytes = stream.reason.len().max(stream.reasoning_alias.len()).max(stream.detail_bytes);
            if bytes == 0 { "Thinking".to_string() } else { format!("Thinking · {bytes} bytes received") }
        } else {
            return;
        };
        let step = self.step.get_or_insert_with(|| {
            lumen_proto::Step::new(sink.step_id(), lumen_proto::StepKind::Think, crate::util::now_ms())
        });
        step.title = Some(label);
        sink.step(step.clone());
        self.sent = Instant::now();
    }
    fn close(&mut self, state: StepState) {
        if let (Some(sink), Some(mut step)) = (self.sink, self.step.take()) {
            step.state = state;
            step.title = None;
            step.ms = Some(crate::util::now_ms() - step.started_at);
            sink.step(step);
        }
    }
}
impl Drop for Activity<'_> {
    fn drop(&mut self) {
        self.close(StepState::Stopped);
    }
}
