//! Serialized daemon state transitions. Socket I/O, worker execution and
//! snapshots stay outside the lock; only small control messages reach Fai.

use std::io;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use fai_driver::candidate::Tool;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::protocol::{InitResult, PROTOCOL_VERSION, Request, Response};

#[derive(Deserialize)]
pub(crate) enum Action {
    Reply(Response),
    Compile,
    Run,
    Test,
    Subscribe,
    Shutdown,
    Close,
    Discard,
}

pub(crate) struct Control {
    origin: Instant,
    channel: Mutex<Option<Tool>>,
}

fn micros(duration: Duration) -> i64 {
    i64::try_from(duration.as_micros()).unwrap_or(i64::MAX)
}

fn exchange<T: DeserializeOwned>(channel: &mut Option<Tool>, input: Value) -> io::Result<T> {
    let tool = channel.as_mut().ok_or_else(|| io::Error::other("daemon is stopping"))?;
    let result = tool.exchange(&input);
    if result.is_err() {
        // Losing an acknowledgement leaves the state of active commands
        // unknown. Stop admission; starting over could replay a write.
        channel.take();
    }
    result
}

fn identity() -> InitResult {
    InitResult {
        protocol_version: PROTOCOL_VERSION,
        compiler_version: env!("CARGO_PKG_VERSION").into(),
        compiler_build_id: fai_driver::running_tool_id().to_owned(),
    }
}

impl Control {
    pub(crate) fn new(limit: Duration) -> io::Result<Self> {
        let mut tool = Tool::start("daemon")?;
        tool.exchange::<()>(&json!({
            "host": identity(), "pid": std::process::id(), "idle": micros(limit)
        }))?;
        Ok(Self { origin: Instant::now(), channel: Mutex::new(Some(tool)) })
    }

    fn lock(&self) -> MutexGuard<'_, Option<Tool>> {
        self.channel.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn time(&self) -> i64 {
        micros(self.origin.elapsed())
    }

    pub(crate) fn begin(
        &self,
        id: u64,
        peak: u64,
        request: &Request,
    ) -> io::Result<(Action, Activity<'_>)> {
        let kind = match request {
            Request::Initialize(_) => "Initialize",
            Request::Command(_) => "Command",
            Request::Run(_) => "Run",
            Request::Test(_) => "Test",
            Request::Input(_) | Request::InputEof => "Input",
            Request::Tap => "Tap",
            Request::Status => "Status",
            Request::Shutdown => "Shutdown",
            Request::Exit => "Exit",
        };
        let mut message = json!({"event":"begin", "connection":id, "peak":peak, "kind":kind});
        if let Request::Initialize(client) = request {
            message["client"] = json!(client);
        }
        let mut channel = self.lock();
        message["time"] = json!(self.time());
        let action = exchange(&mut channel, message)?;
        Ok((action, Activity { control: self, id }))
    }

    pub(crate) fn record(&self, elapsed: Duration) {
        let _ = exchange::<()>(&mut self.lock(), json!({"event":"record", "time":micros(elapsed)}));
    }

    pub(crate) fn disconnect(&self, id: u64) {
        let _ = exchange::<()>(&mut self.lock(), json!({"event":"disconnect", "connection":id}));
    }

    pub(crate) fn expire_if_idle(&self, exit: impl FnOnce()) {
        let mut channel = self.lock();
        let expired = exchange::<bool>(&mut channel, json!({"event":"tick", "time":self.time()}));
        if expired.unwrap_or(true) {
            // End admission before releasing the mutex, including when the
            // control process was lost. No new work can race the idle decision.
            if let Some(tool) = channel.take() {
                let _ = tool.finish();
            }
            exit();
        }
    }

    pub(crate) fn close(&self) {
        if let Some(tool) = self.lock().take() {
            let _ = tool.finish();
        }
    }
}

/// Retain the request in the Fai active set through the final write, even
/// when a read is cancelled or the connection thread unwinds.
pub(crate) struct Activity<'a> {
    control: &'a Control,
    id: u64,
}

impl Drop for Activity<'_> {
    fn drop(&mut self) {
        let mut channel = self.control.lock();
        let _ = exchange::<()>(
            &mut channel,
            json!({
                "event":"end", "connection":self.id, "time":self.control.time(),
            }),
        );
    }
}

#[cfg(test)]
pub(crate) fn activate_test_compiler() {
    static COMPILER: std::sync::Once = std::sync::Once::new();
    COMPILER.call_once(|| {
        let client = std::env::var_os("FAI_BOOTSTRAP_TEST_CLIENT").unwrap();
        let root = std::path::Path::new(&client).parent().unwrap().parent().unwrap();
        fai_driver::candidate::activate_at(root).unwrap();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::InitParams;

    fn identity() -> InitParams {
        let host = super::identity();
        InitParams {
            protocol_version: host.protocol_version,
            compiler_version: host.compiler_version,
            compiler_build_id: host.compiler_build_id,
            workspace_root: String::new(),
        }
    }

    fn controller() -> Control {
        activate_test_compiler();
        Control::new(Duration::ZERO).unwrap()
    }

    #[test]
    fn active_work_cannot_expire() {
        let control = controller();
        let (_, guard) = control.begin(1, 0, &Request::Initialize(identity())).unwrap();
        control.expire_if_idle(|| panic!("handshake is still active"));
        drop(guard);
    }

    #[test]
    fn idle_time_starts_when_the_last_request_finishes() {
        let control = controller();
        let (_, first) = control.begin(1, 0, &Request::Initialize(identity())).unwrap();
        let (_, second) = control.begin(2, 0, &Request::Initialize(identity())).unwrap();
        drop(second);
        control.expire_if_idle(|| panic!("first request remains active"));
        drop(first);
        let mut expired = false;
        control.expire_if_idle(|| expired = true);
        assert!(expired);
    }

    #[test]
    fn startup_idle_time_is_bounded() {
        let control = controller();
        let mut expired = false;
        control.expire_if_idle(|| expired = true);
        assert!(expired);
    }

    #[test]
    fn request_activity_is_balanced_when_processing_unwinds() {
        let control = controller();
        let result = std::panic::catch_unwind(|| {
            let (_, _active) = control.begin(4, 0, &Request::Initialize(identity())).unwrap();
            panic!("request failed");
        });
        assert!(result.is_err());
        let mut expired = false;
        control.expire_if_idle(|| expired = true);
        assert!(expired);
    }

    #[test]
    fn expiration_holds_the_request_admission_lock() {
        let control = controller();
        control.expire_if_idle(|| assert!(control.channel.try_lock().is_err()));
        assert!(control.begin(1, 0, &Request::Initialize(identity())).is_err());
    }

    #[test]
    fn live_request_guards_prevent_shutdown_until_dropped() {
        let control = controller();
        drop(control.begin(7, 0, &Request::Initialize(identity())).unwrap());
        let (action, active) = control.begin(7, 2, &Request::Status).unwrap();
        let Action::Reply(Response::Status(info)) = action else { panic!("expected status") };
        assert_eq!(info.max_concurrency, 2);
        control.expire_if_idle(|| panic!("active status"));
        drop(active);
        control.close();
    }
}
