//! Use the same throwaway loopback identity in both copies of a compiled test.

pub(super) fn pair(host: &str) -> (String, String) {
    if cfg!(feature = "bootstrap-images")
        && std::env::var_os("FAI_RETAINED_PRIVATE_LOOPBACK").is_some()
        && std::env::var_os("FAI_RETAINED_IMAGES").is_some()
    {
        let data = std::env::var("FAI_RETAINED_LOOPBACK_PAIR").unwrap();
        return serde_json::from_str(&data).unwrap();
    }
    let generated = rcgen::generate_simple_self_signed(vec![host.to_owned()]).unwrap();
    (generated.cert.pem(), generated.key_pair.serialize_pem())
}
