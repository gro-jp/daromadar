//! T-3 fixture binary: `--answer` prints `tlib::only_via_bin()`.
#![forbid(unsafe_code)]

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--answer") {
        println!("{}", tlib::only_via_bin());
    } else {
        println!("no answer");
    }
}
