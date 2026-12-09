//! Testy: wypełnia XDRIVES_DATA połączeniami z plików {"connection":…,"secrets":…}.
use xdrives_core::config::*;
fn main() {
    std::env::var("XDRIVES_DATA").expect("tylko z XDRIVES_DATA");
    let mut st = Stored::default();
    for f in std::env::args().skip(1) {
        let j: serde_json::Value = serde_json::from_slice(&std::fs::read(f).unwrap()).unwrap();
        let c: Connection = serde_json::from_value(j["connection"].clone()).unwrap();
        set_secrets(c.id, &serde_json::from_value(j["secrets"].clone()).unwrap()).unwrap();
        st.connections.push(c);
    }
    save(&st).unwrap();
}
