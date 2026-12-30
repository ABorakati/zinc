//! Whether the computer runs on its battery.

/// Whether the computer runs on its battery now, however full it is. `false` where Zinc cannot tell.
#[cfg(target_os = "macos")]
pub fn on_battery() -> bool {
    /// `kIOPSTimeRemainingUnlimited`: connected to a power source without a time limit.
    const UNLIMITED: f64 = -2.0;
    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPSGetTimeRemainingEstimate() -> f64;
    }
    // SAFETY: the function takes no arguments and returns a number.
    let remaining = unsafe { IOPSGetTimeRemainingEstimate() };
    remaining != UNLIMITED
}

/// Whether the computer runs on its battery now, however full it is. `false` where Zinc cannot tell.
#[cfg(target_os = "windows")]
pub fn on_battery() -> bool {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: `status` is a valid, writable structure for the whole call.
    let known = unsafe { GetSystemPowerStatus(&mut status) } != 0;
    known && status.ACLineStatus == 0
}

/// Whether the computer runs on its battery now, however full it is. `false` where Zinc cannot tell.
#[cfg(target_os = "linux")]
pub fn on_battery() -> bool {
    a_battery_discharges(std::path::Path::new("/sys/class/power_supply"))
}

/// Whether the computer runs on its battery now, however full it is. `false` where Zinc cannot tell.
#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
pub fn on_battery() -> bool {
    false
}

/// Whether one of the computer's own batteries in `dir` discharges. The battery of a mouse has the scope `Device`.
#[cfg(any(target_os = "linux", test))]
fn a_battery_discharges(dir: &std::path::Path) -> bool {
    let Ok(supplies) = std::fs::read_dir(dir) else {
        return false;
    };
    supplies.flatten().any(|supply| {
        let is = |file: &str, value: &str| {
            std::fs::read_to_string(supply.path().join(file)).is_ok_and(|text| text.trim() == value)
        };
        is("type", "Battery") && is("status", "Discharging") && !is("scope", "Device")
    })
}

#[cfg(test)]
mod tests {
    use super::a_battery_discharges;

    #[test]
    fn only_a_discharging_battery_of_the_computer_counts() {
        let dir = std::env::temp_dir().join(format!("zinc-power-{}", std::process::id()));
        let supply = |name: &str, files: &[(&str, &str)]| {
            let one = dir.join(name);
            std::fs::create_dir_all(&one).unwrap();
            for (file, text) in files {
                std::fs::write(one.join(file), format!("{text}\n")).unwrap();
            }
        };
        assert!(!a_battery_discharges(&dir), "a computer without a battery");
        supply("AC", &[("type", "Mains"), ("online", "1")]);
        supply("BAT0", &[("type", "Battery"), ("status", "Charging")]);
        supply("hidpp_battery_0", &[("type", "Battery"), ("status", "Discharging"), ("scope", "Device")]);
        assert!(!a_battery_discharges(&dir), "plugged in, with a wireless mouse");
        supply("BAT0", &[("status", "Discharging")]);
        assert!(a_battery_discharges(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
