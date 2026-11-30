//! Prints one NVIDIA reading, for checking the NVML module on a real PC:
//! `cargo run -p sebwatch-core --example nvidia`.

use sebwatch_core::host::{Host, Native};

fn main() {
    println!(
        "{:#?}",
        Native::new().nvidia(std::time::Duration::from_secs(1))
    );
}
