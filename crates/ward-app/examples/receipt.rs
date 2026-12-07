//! Writes a burn receipt to a PNG through the rail's own path: the demo ask is denied with a
//! reason, the rail offers its receipt, and `ui::render_png` renders it, as "Copy receipt" does
//! before the clipboard.
//!
//! ```sh
//! cargo run -p ward-app --example receipt -- dark proof/receipt-dark.png
//! cargo run -p ward-app --example receipt -- light proof/receipt-light.png
//! ```

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [theme, out] = args.as_slice() else {
        eprintln!("usage: receipt dark|light <out.png>");
        std::process::exit(2);
    };
    let mut rail = ward_app::demo::first_run();
    rail.now = ward_app::feeds::now_ms();
    ward_app::demo::demo_denied(&mut rail);
    // The poll that sees the deny go through offers the receipt.
    rail.expire_replies(0.0);
    let offer = rail.receipts.get(ward_core::demo::ID).expect("a deny on the demo offers its receipt");
    let png = ward_app::ui::render_png(&offer.receipt, theme == "dark").unwrap_or_else(|e| {
        eprintln!("receipt: {e}");
        std::process::exit(1);
    });
    std::fs::write(out, png).unwrap_or_else(|e| {
        eprintln!("receipt: {out}: {e}");
        std::process::exit(1);
    });
    println!("{out}: {}", offer.receipt.byline());
}
