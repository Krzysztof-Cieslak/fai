//! Run the same editor requests against the in-process server or an installed
//! compiler's stdio endpoint. The client still uses ordinary LSP messages.

use std::io::BufReader;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread::{self, JoinHandle};

use camino::Utf8PathBuf;
use lsp_server::{Connection, Message};

pub fn start(root: Utf8PathBuf) -> (Connection, JoinHandle<()>) {
    let (server, client) = Connection::memory();
    let worker = thread::spawn(move || {
        let Some(executable) = std::env::var_os("FAI_BOOTSTRAP_TEST_CLIENT") else {
            #[cfg(not(feature = "rust-reference"))]
            panic!("set FAI_BOOTSTRAP_TEST_CLIENT to the client from scripts/compiler.py ensure");
            #[cfg(feature = "rust-reference")]
            return fai_lsp::serve(&server, root).unwrap();
        };
        assert!(Path::new(&executable).is_absolute());
        let mut child = Command::new(executable)
            .arg("-C")
            .arg(root)
            .arg("lsp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start the installed language server");
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let reader = thread::spawn(move || {
            while let Some(message) = Message::read(&mut output).unwrap() {
                if server.sender.send(message).is_err() {
                    break;
                }
            }
        });
        let mut input = child.stdin.take().unwrap();
        for message in server.receiver {
            let exit = matches!(&message, Message::Notification(n) if n.method == "exit");
            message.write(&mut input).unwrap();
            if exit {
                break;
            }
        }
        drop(input);
        let status = child.wait().unwrap();
        reader.join().unwrap();
        assert!(status.success(), "installed language server exited with {status}");
        eprintln!("FAI_BOOTSTRAP_TEST_CLIENT: completed");
    });
    (client, worker)
}
