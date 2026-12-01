//! Lists all physical monitors and Windows 11 virtual desktops using `ancora-kit`.
//!
//! Run with: `cargo run --example desktops`

use ancora_kit::{VdWorker, win};

fn main() -> ancora_kit::Result<()> {
    ancora_kit::enable_per_monitor_dpi_v2();

    println!("=== Physical Monitors ===");
    for mon in win::monitors() {
        println!(
            "  {} -> {}x{} @ ({}, {})",
            mon.device,
            mon.rect.width(),
            mon.rect.height(),
            mon.rect.left,
            mon.rect.top
        );
    }

    println!("\n=== Virtual Desktops ===");
    let vd = VdWorker::start()?;
    let current = vd.current_desktop_id();
    for d in vd.desktops()? {
        let active = if Some(d.id) == current { " [active]" } else { "" };
        let label = if d.name.is_empty() { "(unnamed)" } else { &d.name };
        println!("  #{} {} — {}{active}", d.number(), label, d.id);
    }

    Ok(())
}
