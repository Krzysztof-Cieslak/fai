//! Private tooling channel to the Fai image from the verified installation.
//! User arguments travel as data, separate from the compiler's control argv.

use std::io::{self, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::Value;

use super::transport::{RESPONSE_LIMIT, pump};

/// A supervised, ordered conversation with a Fai tool. The host supplies the
/// native operations requested by the tool and never replays a lost request.
pub struct Tool {
    child: Child,
    replies: mpsc::Receiver<io::Result<Vec<u8>>>,
}

impl Tool {
    /// Start a private tool, without exposing the host's standard input.
    pub fn start(name: &str) -> io::Result<Self> {
        let kit = super::current().ok_or_else(|| io::Error::other("no active Fai installation"))?;
        let mut child = Command::new(&kit.compiler)
            .args(["tool", name])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let output = child.stdout.take().expect("piped tool output");
        let (sender, replies) = mpsc::sync_channel(1);
        let tool = Self { child, replies };
        std::thread::Builder::new()
            .name("fai-tool-output".into())
            .spawn(move || pump(output, sender, RESPONSE_LIMIT))?;
        Ok(tool)
    }

    /// Exchange one JSON value. Each complete response has a separate size
    /// limit, and a stalled tool cannot hold its host open indefinitely.
    pub fn exchange<T: DeserializeOwned>(
        &mut self,
        message: &impl serde::Serialize,
    ) -> io::Result<T> {
        let mut bytes = serde_json::to_vec(message)?;
        bytes.push(b'\n');
        let input = self.child.stdin.as_mut().expect("piped tool input");
        input.write_all(&bytes)?;
        input.flush()?;
        let line =
            self.replies.recv_timeout(Duration::from_secs(60)).map_err(io::Error::other)??;
        let mut reply: Value = serde_json::from_slice(&line)?;
        if reply["schemaVersion"] != 1 {
            return Err(io::Error::other("incompatible tooling response"));
        }
        if let Some(error) = reply["error"].as_str() {
            return Err(io::Error::other(error.to_owned()));
        }
        let result =
            reply.get_mut("result").ok_or_else(|| io::Error::other("missing tool result"))?;
        Ok(serde_json::from_value(result.take())?)
    }

    /// Require a clean exit after the last reply, including runtime checks.
    pub fn finish(mut self) -> io::Result<()> {
        self.child.stdin.take();
        match self.replies.recv_timeout(Duration::from_secs(10)) {
            Err(mpsc::RecvTimeoutError::Disconnected) => {}
            Err(error) => return Err(io::Error::other(error)),
            Ok(Err(error)) => return Err(error),
            Ok(Ok(_)) => return Err(io::Error::other("unexpected trailing tool response")),
        }
        let status = self.child.wait()?;
        if !status.success() {
            return Err(io::Error::other(format!("Fai tool exited with {status}")));
        }
        Ok(())
    }

    /// Run a tool with one input and one final response.
    pub fn once<T: DeserializeOwned>(name: &str, request: &impl serde::Serialize) -> io::Result<T> {
        let mut tool = Self::start(name)?;
        let reply = tool.exchange(request)?;
        tool.finish()?;
        Ok(reply)
    }
}

impl Drop for Tool {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
