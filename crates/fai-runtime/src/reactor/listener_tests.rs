//! TCP port sharing requires every listener to opt in.

use super::*;

fn local() -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, 0))
}

#[test]
fn port_validation_precedes_platform_selection_and_releases_the_box() {
    let _guard = crate::tests::lock();
    let before = (crate::live_count(), crate::live_bytes());
    let result = fai_net_listen_reuse_port(crate::make_int(i64::MAX));
    assert_eq!(crate::data_tag_of(result), 1);
    let message = crate::fai_data_field(result, 0);
    assert_eq!(crate::read_string(message), b"port must be in 0..65535");
    crate::fai_drop(message);
    crate::fai_drop(result);
    assert_eq!((crate::live_count(), crate::live_bytes()), before);
}

#[cfg(not(target_os = "linux"))]
#[test]
fn unsupported_platforms_never_fall_back_to_an_exclusive_socket() {
    assert_eq!(bind_listener(local(), true).unwrap_err().kind(), io::ErrorKind::Unsupported);
}

#[cfg(target_os = "linux")]
#[test]
fn an_exclusive_listener_refuses_a_shared_bind() {
    let first = bind_listener(local(), false).unwrap();
    let error = bind_listener(first.local_addr().unwrap(), true).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AddrInUse);
}

#[cfg(target_os = "linux")]
#[test]
fn a_shared_listener_refuses_an_exclusive_bind() {
    let first = bind_listener(local(), true).unwrap();
    let error = bind_listener(first.local_addr().unwrap(), false).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AddrInUse);
}

#[cfg(target_os = "linux")]
#[track_caller]
fn check_accept(listeners: &mut [TcpListener]) {
    let addr = listeners[0].local_addr().unwrap();
    let mut poll = Poll::new().unwrap();
    for (index, listener) in listeners.iter_mut().enumerate() {
        let socket = socket2::SockRef::from(&*listener);
        assert!(socket.nonblocking().unwrap());
        assert!(socket.reuse_port().unwrap());
        poll.registry().register(listener, Token(index), Interest::READABLE).unwrap();
    }
    let peer = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(5)).unwrap();
    // The client can finish connecting before the server has processed the
    // final ACK. Wait for the selected queue without assuming which one wins.
    let mut events = Events::with_capacity(listeners.len());
    poll.poll(&mut events, Some(Duration::from_secs(5))).unwrap();
    let index = events.iter().next().expect("no listener became readable").token().0;
    let (_stream, remote) = listeners[index].accept().unwrap();
    assert_eq!(remote, peer.local_addr().unwrap());
    for listener in listeners {
        assert_eq!(listener.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn each_shared_listener_has_its_own_nonblocking_queue() {
    let first = bind_listener(local(), true).unwrap();
    let addr = first.local_addr().unwrap();
    assert_ne!(addr.port(), 0);
    let second = bind_listener(addr, true).unwrap();
    assert_eq!(second.local_addr().unwrap(), addr);
    check_accept(&mut [first, second]);
}

#[cfg(target_os = "linux")]
#[test]
fn another_process_can_join_and_leave_without_stopping_the_listener() {
    use std::process::{Command, Stdio};

    use wait_timeout::ChildExt;

    let first = bind_listener(local(), true).unwrap();
    let addr = first.local_addr().unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "reactor::listener_tests::shared_bind_child", "--nocapture"])
        .env("FAI_SHARED_BIND_TEST", addr.to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let status = child.wait_timeout(Duration::from_secs(20)).unwrap();
    if status.is_none() {
        child.kill().unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(status.is_some() && output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains(&format!("joined {addr}")));
    check_accept(&mut [first]);
}

#[cfg(target_os = "linux")]
#[test]
fn shared_bind_child() {
    let Ok(addr) = std::env::var("FAI_SHARED_BIND_TEST") else { return };
    let addr = addr.parse::<SocketAddr>().unwrap();
    assert!(addr.ip().is_loopback());
    let second = bind_listener(addr, true).unwrap();
    println!("joined {}", second.local_addr().unwrap());
}
