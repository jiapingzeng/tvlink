//! `cargo run -p tvlink-core --example fake_tv`, then pair with 127.0.0.1:3999.

#[path = "../tests/common/mod.rs"]
mod common;

#[tokio::main]
async fn main() {
    // `fake_tv hide` keeps the game settings to itself, as a C2 does.
    let mut tv = common::Tv::default();
    if std::env::args().any(|a| a == "hide") {
        tv.withheld = tv.other.keys().map(|k| &*k.clone().leak()).collect();
        tv.withheld.push("motionProOLED");
    }
    let (addr, tv) = common::start("127.0.0.1:3999", tv).await;
    println!("fake TV on {addr}");
    let mut seen = 0;
    loop {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let tv = tv.lock().unwrap();
        for uri in &tv.log[seen..] {
            if !uri.contains("/get") {
                println!("{uri}  (power: {}, app: {}, volume: {}, picture: {:?}, other: {:?})", tv.power, tv.app, tv.volume, tv.picture, tv.other);
            }
        }
        seen = tv.log.len();
    }
}
