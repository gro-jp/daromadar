//! The machine load when `cargo xtask test-budget` runs (spec 11 §5.2, decision 52).
//!
//! The fast tier's 5 s total is a wall-clock budget, so it only means something when the machine
//! had CPU to spare. test-budget samples the 1-minute load average before anything is built
//! (`cargo xtask verify` at its start, a standalone `test-budget` at its own start) and compares it
//! with **half** the number of **physical** cores. Hyperthreads share a core's execution units, and
//! once outside work holds about half the CPU the total measures the cores that are left, not the
//! tests. Above half (more than 4 on the 8-core, 16-thread dev machine) the machine is busy and the
//! total is not judged; at or below half it is.
//!
//! - macOS: `sysctl -n vm.loadavg` and `sysctl -n hw.physicalcpu`, both under `LC_ALL=C`;
//! - Linux: `/proc/loadavg`, and the unique (`physical id`, `core id`) pairs of `/proc/cpuinfo`.
//!
//! When the physical core count cannot be read (no topology fields, for example on many ARM
//! kernels), the logical CPU count stands in: a higher count makes the exemption rarer, never more
//! common. The parsers are pure functions over the command's or file's text; [`read`] does the
//! reading through an injected [`Exec`] and file reader, so unit tests never call `sysctl` or open
//! `/proc`.

use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::path::Path;

use anyhow::{Context as _, bail};

use crate::verify::exec::{Cmd, Exec};

/// `sysctl` on macOS. An absolute path, so a `PATH` without `/usr/sbin` cannot hide the load.
pub const MACOS_SYSCTL: &str = "/usr/sbin/sysctl";

/// The Linux load-average file.
pub const PROC_LOADAVG: &str = "/proc/loadavg";

/// The Linux CPU description file.
pub const PROC_CPUINFO: &str = "/proc/cpuinfo";

/// A load average in hundredths (`25.46` is `LoadAverage(2546)`), the precision both kernels
/// print. Kept as an integer so comparisons with the core count are exact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct LoadAverage(pub u32);

impl fmt::Display for LoadAverage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{:02}", self.0 / 100, self.0 % 100)
    }
}

/// The core count the load is compared with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cores {
    /// How many.
    pub count: usize,
    /// True for physical cores; false when the logical CPU count stood in.
    pub physical: bool,
}

impl fmt::Display for Cores {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.physical {
            write!(f, "{} physical cores", self.count)
        } else {
            write!(f, "{} logical CPUs", self.count)
        }
    }
}

/// The machine's load at measurement time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Load {
    /// The 1-minute load average.
    pub one_minute: LoadAverage,
    /// The cores it is compared with.
    pub cores: Cores,
}

impl Load {
    /// True when the 1-minute load average is above half the core count (load > cores / 2): outside
    /// work then holds about half the CPU or more, so a wall-clock total measures the cores that
    /// are left, not the tests. Compared exactly as 2 × load > cores, in hundredths, with no
    /// rounding: on 8 cores 4.00 is judged and 4.01 is busy; on 7 cores 3.50 is judged and 3.51 is
    /// busy.
    pub fn busy(&self) -> bool {
        let cores_hundredths = u64::try_from(self.cores.count)
            .unwrap_or(u64::MAX)
            .saturating_mul(100);
        u64::from(self.one_minute.0).saturating_mul(2) > cores_hundredths
    }
}

impl fmt::Display for Load {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "load {} on {}", self.one_minute, self.cores)
    }
}

/// True when the value of the `CI` variable marks a CI run. GitHub Actions sets `CI=true`; any
/// non-empty value other than `false` or `0` counts, so an unusual spelling keeps the strict rule.
pub fn is_ci(value: Option<&str>) -> bool {
    value
        .map(str::trim)
        .is_some_and(|v| !v.is_empty() && !v.eq_ignore_ascii_case("false") && v != "0")
}

/// The 1-minute load average from the output of `sysctl -n vm.loadavg` on macOS:
/// `{ 25.46 10.69 8.71 }`.
///
/// # Errors
///
/// Text that does not start with a load average.
pub fn parse_sysctl(text: &str) -> anyhow::Result<LoadAverage> {
    let inner = text.trim().trim_start_matches('{');
    first_field(inner)
        .with_context(|| format!("unexpected `sysctl -n vm.loadavg` output `{}`", text.trim()))
}

/// The 1-minute load average from the content of `/proc/loadavg` on Linux:
/// `0.52 0.58 0.59 1/389 12345`.
///
/// # Errors
///
/// Text that does not start with a load average.
pub fn parse_proc(text: &str) -> anyhow::Result<LoadAverage> {
    first_field(text)
        .with_context(|| format!("unexpected {PROC_LOADAVG} content `{}`", text.trim()))
}

/// The physical core count from the output of `sysctl -n hw.physicalcpu` on macOS (`8`).
///
/// # Errors
///
/// Anything but a positive integer.
pub fn parse_physicalcpu(text: &str) -> anyhow::Result<usize> {
    let text = text.trim();
    match text.parse::<usize>() {
        Ok(count) if count > 0 => Ok(count),
        _ => bail!("unexpected `sysctl -n hw.physicalcpu` output `{text}`"),
    }
}

/// The physical core count from `/proc/cpuinfo` on Linux: the number of unique (`physical id`,
/// `core id`) pairs over all `processor` entries. `None` when there is no entry or any entry lacks
/// either field (the caller then uses the logical CPU count).
pub fn parse_cpuinfo(text: &str) -> Option<usize> {
    let mut cores = BTreeSet::new();
    // (physical id, core id) of the entry being read; `None` before the first `processor` line.
    let mut entry: Option<(Option<String>, Option<String>)> = None;
    let mut finish = |entry: Option<(Option<String>, Option<String>)>| match entry {
        None => Some(()),
        Some((Some(package), Some(core))) => {
            cores.insert((package, core));
            Some(())
        }
        Some(_) => None,
    };
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim().to_owned();
        match key.trim() {
            "processor" => finish(entry.replace((None, None)))?,
            "physical id" => {
                if let Some(fields) = entry.as_mut() {
                    fields.0 = Some(value);
                }
            }
            "core id" => {
                if let Some(fields) = entry.as_mut() {
                    fields.1 = Some(value);
                }
            }
            _ => {}
        }
    }
    let seen_any = entry.is_some();
    finish(entry)?;
    (seen_any && !cores.is_empty()).then_some(cores.len())
}

/// The first whitespace-separated field as a load average.
fn first_field(text: &str) -> anyhow::Result<LoadAverage> {
    let field = text.split_whitespace().next().context("no load average")?;
    parse_decimal(field)
}

/// Parses a non-negative decimal (`25.46`, `3`, `0.5`; a `,` decimal separator from a non-C
/// locale is accepted) into hundredths. Digits below a hundredth are dropped.
fn parse_decimal(field: &str) -> anyhow::Result<LoadAverage> {
    let (whole, fraction) = field.split_once(['.', ',']).unwrap_or((field, ""));
    let digits = |s: &str| s.chars().all(|c| c.is_ascii_digit());
    if whole.is_empty() || !digits(whole) || !digits(fraction) {
        bail!("`{field}` is not a load average");
    }
    let whole: u32 = whole
        .parse()
        .with_context(|| format!("`{field}` is out of range"))?;
    let mut hundredths: u32 = 0;
    for (position, digit) in fraction.chars().take(2).enumerate() {
        let scale = if position == 0 { 10 } else { 1 };
        hundredths += digit.to_digit(10).unwrap_or(0) * scale;
    }
    whole
        .checked_mul(100)
        .and_then(|w| w.checked_add(hundredths))
        .map(LoadAverage)
        .with_context(|| format!("`{field}` is out of range"))
}

/// Runs `sysctl -n <oid>` under `LC_ALL=C` and returns its standard output.
fn sysctl(exec: &mut dyn Exec, oid: &str) -> anyhow::Result<String> {
    let cmd = Cmd::new(MACOS_SYSCTL).args(["-n", oid]).env("LC_ALL", "C");
    let output = exec
        .output(&cmd)
        .with_context(|| format!("running `{}`", cmd.display()))?;
    if !output.status.success() {
        bail!("`{}` failed ({})", cmd.display(), output.status);
    }
    Ok(output.stdout)
}

/// Reads the 1-minute load average on `os` (`std::env::consts::OS`).
///
/// # Errors
///
/// Another OS, a `sysctl` that cannot start or exits non-zero, an unreadable file, or text that
/// does not parse.
pub fn read_one_minute(
    os: &str,
    exec: &mut dyn Exec,
    read_file: &dyn Fn(&Path) -> io::Result<String>,
) -> anyhow::Result<LoadAverage> {
    match os {
        "macos" => parse_sysctl(&sysctl(exec, "vm.loadavg")?),
        "linux" => {
            let text = read_file(Path::new(PROC_LOADAVG))
                .with_context(|| format!("reading {PROC_LOADAVG}"))?;
            parse_proc(&text)
        }
        other => bail!("no load average reader for `{other}`"),
    }
}

/// The physical core count on `os`, or `logical` CPUs when it cannot be read.
pub fn read_cores(
    os: &str,
    exec: &mut dyn Exec,
    read_file: &dyn Fn(&Path) -> io::Result<String>,
    logical: usize,
) -> Cores {
    let physical = match os {
        "macos" => sysctl(exec, "hw.physicalcpu")
            .and_then(|text| parse_physicalcpu(&text))
            .ok(),
        "linux" => read_file(Path::new(PROC_CPUINFO))
            .ok()
            .and_then(|text| parse_cpuinfo(&text)),
        _ => None,
    };
    match physical {
        Some(count) => Cores {
            count,
            physical: true,
        },
        None => Cores {
            count: logical,
            physical: false,
        },
    }
}

/// The load at measurement time: the 1-minute average and the cores it is compared with.
///
/// # Errors
///
/// As [`read_one_minute`]; the core count never fails (it falls back to `logical`).
pub fn read(
    os: &str,
    exec: &mut dyn Exec,
    read_file: &dyn Fn(&Path) -> io::Result<String>,
    logical: usize,
) -> anyhow::Result<Load> {
    let one_minute = read_one_minute(os, exec, read_file)?;
    let cores = read_cores(os, exec, read_file, logical);
    Ok(Load { one_minute, cores })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify::exec::fake::FakeExec;

    fn no_file(_: &Path) -> io::Result<String> {
        Err(io::Error::new(io::ErrorKind::NotFound, "no such file"))
    }

    fn physical(count: usize) -> Cores {
        Cores {
            count,
            physical: true,
        }
    }

    /// Two packages of two cores with two hyperthreads each: 8 logical CPUs, 4 physical cores.
    const CPUINFO_2X2X2: &str = "\
processor\t: 0\nvendor_id\t: GenuineIntel\nphysical id\t: 0\nsiblings\t: 4\ncore id\t\t: 0\ncpu cores\t: 2\n\n\
processor\t: 1\nphysical id\t: 0\ncore id\t\t: 1\n\n\
processor\t: 2\nphysical id\t: 0\ncore id\t\t: 0\n\n\
processor\t: 3\nphysical id\t: 0\ncore id\t\t: 1\n\n\
processor\t: 4\nphysical id\t: 1\ncore id\t\t: 0\n\n\
processor\t: 5\nphysical id\t: 1\ncore id\t\t: 1\n\n\
processor\t: 6\nphysical id\t: 1\ncore id\t\t: 0\n\n\
processor\t: 7\nphysical id\t: 1\ncore id\t\t: 1\n";

    /// An ARM-style file without topology fields.
    const CPUINFO_ARM: &str = "\
processor\t: 0\nBogoMIPS\t: 48.00\nFeatures\t: fp asimd\nCPU implementer\t: 0x41\n\n\
processor\t: 1\nBogoMIPS\t: 48.00\nFeatures\t: fp asimd\nCPU implementer\t: 0x41\n";

    #[test]
    fn macos_sysctl_output_parses() {
        assert_eq!(
            parse_sysctl("{ 25.46 10.69 8.71 }\n").unwrap(),
            LoadAverage(2546)
        );
        assert_eq!(parse_sysctl("{ 0.05 0.10 0.20 }").unwrap(), LoadAverage(5));
        assert_eq!(
            parse_sysctl("{ 250.00 199.12 120.7 }").unwrap(),
            LoadAverage(25_000)
        );
        assert_eq!(
            parse_sysctl("{ 1,50 1,20 1,00 }").unwrap(),
            LoadAverage(150)
        );
        for bad in ["", "{ }", "{ abc 1.0 2.0 }", "{ -1.00 0 0 }", "{ .5 0 0 }"] {
            assert!(parse_sysctl(bad).is_err(), "{bad:?} must not parse");
        }
    }

    #[test]
    fn linux_proc_loadavg_parses() {
        assert_eq!(
            parse_proc("0.52 0.58 0.59 1/389 12345\n").unwrap(),
            LoadAverage(52)
        );
        assert_eq!(
            parse_proc("17.00 3.00 1.00 9/1024 77").unwrap(),
            LoadAverage(1700)
        );
        assert_eq!(parse_proc("3 2 1 1/2 3").unwrap(), LoadAverage(300));
        assert_eq!(parse_proc("1.239 0 0 1/2 3").unwrap(), LoadAverage(123));
        assert_eq!(parse_proc("0.5 0 0 1/2 3").unwrap(), LoadAverage(50));
        for bad in ["", "  \n", "x.52 0.58", "1.2.3 0 0", "99999999999 0 0"] {
            assert!(parse_proc(bad).is_err(), "{bad:?} must not parse");
        }
    }

    #[test]
    fn macos_physicalcpu_parses() {
        assert_eq!(parse_physicalcpu("8\n").unwrap(), 8);
        assert_eq!(parse_physicalcpu(" 64 ").unwrap(), 64);
        for bad in ["", "0", "-2", "eight", "8 16"] {
            assert!(parse_physicalcpu(bad).is_err(), "{bad:?} must not parse");
        }
    }

    #[test]
    fn linux_cpuinfo_counts_unique_package_and_core_pairs() {
        assert_eq!(parse_cpuinfo(CPUINFO_2X2X2), Some(4));
        // One package, no hyperthreads.
        let single = "processor : 0\nphysical id : 0\ncore id : 0\n\nprocessor : 1\nphysical id : 0\ncore id : 1\n";
        assert_eq!(parse_cpuinfo(single), Some(2));
    }

    #[test]
    fn linux_cpuinfo_without_topology_falls_back() {
        assert_eq!(parse_cpuinfo(CPUINFO_ARM), None);
        assert_eq!(parse_cpuinfo(""), None);
        // One entry missing `core id` is enough to distrust the rest.
        let partial =
            "processor : 0\nphysical id : 0\ncore id : 0\n\nprocessor : 1\nphysical id : 0\n";
        assert_eq!(parse_cpuinfo(partial), None);
        let first_partial =
            "processor : 0\nphysical id : 0\n\nprocessor : 1\nphysical id : 0\ncore id : 1\n";
        assert_eq!(parse_cpuinfo(first_partial), None);
        // Fields before any `processor` line belong to no entry.
        assert_eq!(parse_cpuinfo("physical id : 0\ncore id : 0\n"), None);
    }

    #[test]
    fn load_displays_with_two_decimals_and_the_core_kind() {
        let load = Load {
            one_minute: LoadAverage(5730),
            cores: physical(8),
        };
        assert_eq!(load.to_string(), "load 57.30 on 8 physical cores");
        let logical = Cores {
            count: 16,
            physical: false,
        };
        assert_eq!(logical.to_string(), "16 logical CPUs");
        assert_eq!(LoadAverage(5).to_string(), "0.05");
    }

    #[test]
    fn busy_means_load_strictly_above_half_the_cores() {
        let at = |hundredths, count| Load {
            one_minute: LoadAverage(hundredths),
            cores: physical(count),
        };
        // Exactly half is judged; one hundredth above is busy.
        assert!(!at(400, 8).busy());
        assert!(at(401, 8).busy());
        // An odd core count: half is 3.5, no rounding either way.
        assert!(!at(350, 7).busy());
        assert!(at(351, 7).busy());
        assert!(!at(0, 1).busy());
        assert!(!at(50, 1).busy());
        assert!(at(51, 1).busy());
        // The verify runs of decision 52: 6.03 was judged under the old rule, busy under this one.
        assert!(at(603, 8).busy());
        assert!(at(1011, 8).busy());
        assert!(!at(310, 8).busy());
        assert!(!at(800, 16).busy());
        assert!(at(801, 16).busy());
        assert!(at(1, 0).busy());
        // No overflow at the extremes.
        assert!(at(u32::MAX, 8).busy());
        assert!(!at(u32::MAX, usize::MAX).busy());
    }

    #[test]
    fn ci_values() {
        for on in ["true", "TRUE", "1", "yes", " true "] {
            assert!(is_ci(Some(on)), "{on:?}");
        }
        for off in ["false", "False", "0", "", "  "] {
            assert!(!is_ci(Some(off)), "{off:?}");
        }
        assert!(!is_ci(None));
    }

    #[test]
    fn macos_reads_both_sysctls_under_the_c_locale() {
        let mut exec = FakeExec::new();
        exec.reply(0, "{ 57.30 40.00 30.00 }\n", "")
            .reply(0, "8\n", "");
        let load = read("macos", &mut exec, &no_file, 16).unwrap();
        assert_eq!(
            load,
            Load {
                one_minute: LoadAverage(5730),
                cores: physical(8)
            }
        );
        assert_eq!(
            exec.lines(),
            [
                "LC_ALL=C /usr/sbin/sysctl -n vm.loadavg",
                "LC_ALL=C /usr/sbin/sysctl -n hw.physicalcpu"
            ]
        );
    }

    #[test]
    fn macos_failures() {
        let mut exec = FakeExec::new();
        exec.reply(1, "", "unknown oid");
        let err = read("macos", &mut exec, &no_file, 16).unwrap_err();
        assert!(
            format!("{err:#}").contains("failed (exit status 1)"),
            "{err:#}"
        );
        let mut exec = FakeExec::new();
        exec.not_found();
        assert!(read("macos", &mut exec, &no_file, 16).is_err());
        // A failing `hw.physicalcpu` falls back to the logical count.
        let mut exec = FakeExec::new();
        exec.reply(0, "{ 3.00 2.00 1.00 }", "").reply(1, "", "");
        let load = read("macos", &mut exec, &no_file, 16).unwrap();
        assert_eq!(
            load.cores,
            Cores {
                count: 16,
                physical: false
            }
        );
    }

    #[test]
    fn linux_reads_proc_files_and_spawns_nothing() {
        let mut exec = FakeExec::new();
        let files = |path: &Path| match path.to_str() {
            Some(PROC_LOADAVG) => Ok("33.10 20.00 10.00 5/900 4242\n".to_owned()),
            Some(PROC_CPUINFO) => Ok(CPUINFO_2X2X2.to_owned()),
            _ => no_file(path),
        };
        let load = read("linux", &mut exec, &files, 8).unwrap();
        assert_eq!(
            load,
            Load {
                one_minute: LoadAverage(3310),
                cores: physical(4)
            }
        );
        assert!(exec.seen.is_empty());
        let arm = |path: &Path| match path.to_str() {
            Some(PROC_LOADAVG) => Ok("1.00 1.00 1.00 1/2 3\n".to_owned()),
            Some(PROC_CPUINFO) => Ok(CPUINFO_ARM.to_owned()),
            _ => no_file(path),
        };
        assert_eq!(
            read("linux", &mut exec, &arm, 2).unwrap().cores,
            Cores {
                count: 2,
                physical: false
            }
        );
        let loadavg_only = |path: &Path| match path.to_str() {
            Some(PROC_LOADAVG) => Ok("1.00 1.00 1.00 1/2 3\n".to_owned()),
            _ => no_file(path),
        };
        assert!(
            !read("linux", &mut exec, &loadavg_only, 6)
                .unwrap()
                .cores
                .physical
        );
        let err = read("linux", &mut exec, &no_file, 8).unwrap_err();
        assert!(
            format!("{err:#}").contains("reading /proc/loadavg"),
            "{err:#}"
        );
    }

    #[test]
    fn other_systems_have_no_reader() {
        let mut exec = FakeExec::new();
        let err = read("windows", &mut exec, &no_file, 4).unwrap_err();
        assert!(err.to_string().contains("`windows`"));
        assert_eq!(
            read_cores("windows", &mut exec, &no_file, 4),
            Cores {
                count: 4,
                physical: false
            }
        );
        assert!(exec.seen.is_empty());
    }
}
