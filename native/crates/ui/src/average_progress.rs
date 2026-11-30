#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AveragePhase {
    Starting,
    WaitingForTrigger,
    Capturing,
    Pending,
    Rejected,
    Stopping,
    Incomplete,
    Complete,
    Stopped,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AverageProgress {
    pub count: usize,
    pub target: usize,
    pub phase: AveragePhase,
}

impl AverageProgress {
    pub(crate) fn start(config: &vna_core::SessionConfig) -> Self {
        let averaging = &config.acquisition.averaging;
        Self {
            count: 0,
            target: if matches!(averaging.mode.as_str(), "linear" | "peak") {
                averaging.count
            } else {
                0
            },
            phase: AveragePhase::Starting,
        }
    }

    pub(crate) fn observe(
        &mut self,
        measurement: Option<&vna_core::Measurement>,
        trigger: &vna_core::trigger::Report,
        target: usize,
    ) {
        if matches!(self.phase, AveragePhase::Stopping | AveragePhase::Failed) {
            return;
        }
        if let Some(measurement) = measurement {
            self.count = measurement.average_count;
            self.target = target;
            self.phase = if measurement.metadata.get("smart_hit_state").and_then(|value| value.as_str()) == Some("pending") {
                AveragePhase::Pending
            } else if measurement.metadata.get("rejected").and_then(|value| value.as_bool()) == Some(true) {
                AveragePhase::Rejected
            } else {
                AveragePhase::Capturing
            };
        } else if trigger.state == "waiting" {
            self.phase = AveragePhase::WaitingForTrigger;
        }
    }

    pub(crate) fn finish(&mut self) {
        if self.phase != AveragePhase::Failed {
            self.phase = if self.target == 0 {
                AveragePhase::Stopped
            } else if self.count >= self.target {
                AveragePhase::Complete
            } else {
                AveragePhase::Incomplete
            };
        }
    }
}
