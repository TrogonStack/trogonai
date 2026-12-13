//! What the host process is doing while a component starts, read from Linux procfs.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Component, Path};

const TASK_LIMIT: usize = 32;
const CGROUP_LIMIT: usize = 8;

#[derive(Debug, PartialEq)]
struct ProcessWork {
    state: char,
    user_ticks: u64,
    system_ticks: u64,
    threads: u64,
}

fn read_bounded(path: &Path, limit: usize) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take((limit + 1) as u64).read_to_end(&mut bytes).ok()?;
    if bytes.len() > limit {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn process_work(stat: &str) -> Option<ProcessWork> {
    let (_, fields) = stat.rsplit_once(") ")?;
    let fields: Vec<_> = fields.split_ascii_whitespace().take(18).collect();
    let state = fields.first()?.chars().next()?;
    if fields.first()?.len() != 1 || !state.is_ascii_alphabetic() {
        return None;
    }
    Some(ProcessWork {
        state,
        user_ticks: fields.get(11)?.parse().ok()?,
        system_ticks: fields.get(12)?.parse().ok()?,
        threads: fields.get(17)?.parse().ok()?,
    })
}

fn quota_report(text: Option<String>) -> String {
    let Some(text) = text else {
        return "unavailable".to_owned();
    };
    let fields: Vec<_> = text.split_ascii_whitespace().collect();
    let [quota, period] = fields.as_slice() else {
        return "unavailable".to_owned();
    };
    let Ok(period) = period.parse::<u64>() else {
        return "unavailable".to_owned();
    };
    if period == 0 {
        return "unavailable".to_owned();
    }
    if *quota == "max" {
        format!("unlimited period_usec={period}")
    } else if let Ok(quota) = quota.parse::<u64>() {
        if quota == 0 {
            return "unavailable".to_owned();
        }
        format!("quota_usec={quota} period_usec={period}")
    } else {
        "unavailable".to_owned()
    }
}

fn cumulative_cpu_stat(text: Option<String>) -> Option<BTreeMap<&'static str, u64>> {
    let text = text?;
    let mut counters = BTreeMap::new();
    for line in text.lines() {
        let mut fields = line.split_ascii_whitespace();
        let key = match fields.next()? {
            "usage_usec" => "usage_usec",
            "user_usec" => "user_usec",
            "system_usec" => "system_usec",
            "nr_periods" => "nr_periods",
            "nr_throttled" => "nr_throttled",
            "throttled_usec" => "throttled_usec",
            _ => continue,
        };
        let value = fields.next()?.parse::<u64>().ok()?;
        if fields.next().is_some() {
            return None;
        }
        counters.insert(key, value);
    }
    (!counters.is_empty()).then_some(counters)
}

fn cgroup_report(process: &Path) -> String {
    let Some(cgroups) = read_bounded(&process.join("cgroup"), 4096) else {
        return "unavailable".to_owned();
    };
    let Some(group) = cgroups.lines().find_map(|line| line.strip_prefix("0::")) else {
        return "unavailable".to_owned();
    };
    if !group.starts_with('/')
        || Path::new(group)
            .components()
            .any(|part| !matches!(part, Component::RootDir | Component::Normal(_)))
    {
        return "unavailable".to_owned();
    }
    let root = Path::new("/sys/fs/cgroup");
    let mut directory = root.join(group.trim_start_matches('/'));
    let mut reports = Vec::new();
    for depth in 0..CGROUP_LIMIT {
        let quota = quota_report(read_bounded(&directory.join("cpu.max"), 128));
        let counters = cumulative_cpu_stat(read_bounded(&directory.join("cpu.stat"), 4096));
        reports.push(format!(
            "ancestor_depth={depth} {quota} cumulative_cpu_stat={counters:?}"
        ));
        if directory == root || !directory.pop() {
            break;
        }
    }
    format!("{reports:?}")
}

pub(super) fn report(pid: u32) -> String {
    let process = Path::new("/proc").join(pid.to_string());
    let work = read_bounded(&process.join("stat"), 4096).and_then(|stat| process_work(&stat));
    let process_report = work.map(|work| {
        format!(
            "state={} user_ticks={} system_ticks={} threads={}",
            work.state, work.user_ticks, work.system_ticks, work.threads
        )
    });
    let mut states = BTreeMap::new();
    let mut wait_channels = BTreeMap::new();
    let mut sampled = 0;
    let mut unreadable = 0;
    let mut task_limit_reached = false;
    let tasks_available = if let Ok(entries) = std::fs::read_dir(process.join("task")) {
        for (index, entry) in entries.take(TASK_LIMIT + 1).enumerate() {
            if index == TASK_LIMIT {
                task_limit_reached = true;
                break;
            }
            let Ok(entry) = entry else {
                unreadable += 1;
                continue;
            };
            if let Some(work) = read_bounded(&entry.path().join("stat"), 4096).and_then(|stat| process_work(&stat)) {
                *states.entry(work.state).or_insert(0) += 1;
                sampled += 1;
            } else {
                unreadable += 1;
            }
            if let Some(channel) = read_bounded(&entry.path().join("wchan"), 64) {
                let channel = channel.trim();
                if !channel.is_empty() && channel.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') {
                    *wait_channels.entry(channel.to_owned()).or_insert(0) += 1;
                }
            }
        }
        true
    } else {
        false
    };
    let test_parallelism = std::thread::available_parallelism().ok().map(usize::from);
    let cgroups = cgroup_report(&process);
    format!(
        "process={process_report:?} test_available_parallelism={test_parallelism:?} tasks_available={tasks_available} sampled_tasks={sampled} unreadable_tasks={unreadable} task_limit_reached={task_limit_reached} task_states={states:?} wait_channels={wait_channels:?} cgroups={cgroups}"
    )
}

#[test]
fn startup_work_uses_an_owned_process_without_exposing_its_command() {
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    struct ProbeDirectory(std::path::PathBuf);
    impl Drop for ProbeDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory = std::env::temp_dir().join(format!("trogonai-startup-probe-{}-{stamp}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    let directory = ProbeDirectory(directory);
    // The kernel keeps at most 15 bytes of a process name (TASK_COMM_LEN less
    // its terminator), so a longer name would never appear whole in `stat`.
    let command = directory.0.join("trogonai-probe");
    std::os::unix::fs::symlink("/bin/sleep", &command).unwrap();
    let child = Child(std::process::Command::new(&command).arg("5").spawn().unwrap());
    let process = Path::new("/proc").join(child.0.id().to_string());
    // `spawn` can return before the kernel renames the child: exec releases a
    // vfork parent before it sets the new name, so `stat` may still name the
    // test binary for a moment.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut stat = read_bounded(&process.join("stat"), 4096).unwrap();
    while !stat.contains("(trogonai-probe)") && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
        stat = read_bounded(&process.join("stat"), 4096).unwrap();
    }
    assert!(stat.contains("(trogonai-probe)"), "{stat}");
    let output = report(child.0.id());
    assert!(output.contains("process=Some("), "{output}");
    assert!(output.contains("tasks_available=true"), "{output}");
    assert!(!output.contains("trogonai-probe"));
    assert!(!output.contains("/proc/"));
    assert!(!output.contains("/sys/fs/cgroup"));
}

#[test]
fn missing_or_malformed_cpu_quota_is_unavailable() {
    assert_eq!(quota_report(None), "unavailable");
    assert_eq!(quota_report(Some("invalid 100000".to_owned())), "unavailable");
    assert_eq!(
        quota_report(Some("max 100000".to_owned())),
        "unlimited period_usec=100000"
    );
    assert_eq!(
        quota_report(Some("200000 100000".to_owned())),
        "quota_usec=200000 period_usec=100000"
    );
}
