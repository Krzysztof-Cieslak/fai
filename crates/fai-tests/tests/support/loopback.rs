//! Make embedded port numbers reproducible inside a per-invocation network namespace.

pub(super) fn port(slot: u16) -> u16 {
    if cfg!(feature = "bootstrap-images")
        && std::env::var_os("FAI_RETAINED_PRIVATE_LOOPBACK").is_some()
    {
        24100 + slot
    } else {
        0
    }
}

pub(super) fn listener(slot: u16) -> std::net::TcpListener {
    std::net::TcpListener::bind(("127.0.0.1", port(slot))).unwrap()
}
