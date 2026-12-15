#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
struct Config {
    host_os: String,
    backend: String,
    target: String,
    package_format: String,
    repo_url: String,
    branch: String,
    repo_dir: PathBuf,
    action_file: Option<PathBuf>,
    log_file: PathBuf,
    jobs: Option<usize>,
    saved_build_prog: Option<PathBuf>,
    no_sandbox: bool,
    yes: bool,
    no_tui: bool,
    dry_run: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StepState {
    Pending,
    Running,
    Done,
    Skipped,
    Failed,
}

struct Step {
    name: String,
    state: StepState,
    started: Option<Instant>,
    elapsed: Option<Duration>,
    note: String,
}

struct Tui {
    use_tui: bool,
    active: bool,
    start: Instant,
    last_render: Instant,
    spinner_idx: usize,
    title: String,
    steps: Vec<Step>,
    activity: String,
    sub_percent: i32,
    sub_detail: String,
    logs: VecDeque<String>,
    log_path: PathBuf,
    log_writer: Option<File>,
    dry_run: bool,
}

impl Tui {
    fn new(cfg: &Config, step_names: Vec<String>) -> Self {
        let is_tty = io::stdout().is_terminal() && io::stdin().is_terminal();
        let use_tui = !cfg.no_tui && is_tty;
        let log_writer = if cfg.dry_run {
            None
        } else {
            if let Some(parent) = cfg.log_file.parent() {
                let _ = fs::create_dir_all(parent);
            }
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&cfg.log_file)
                .ok()
        };
        let steps = step_names
            .into_iter()
            .map(|name| Step {
                name,
                state: StepState::Pending,
                started: None,
                elapsed: None,
                note: String::new(),
            })
            .collect();
        let mut title = format!(
            "Civ3Renderer Setup ({} -> {}, {})",
            cfg.host_os, cfg.target, cfg.backend
        );
        if cfg.dry_run {
            title.push_str(" [DRY RUN]");
        }
        Self {
            use_tui,
            active: false,
            start: Instant::now(),
            last_render: Instant::now() - Duration::from_secs(1),
            spinner_idx: 0,
            title,
            steps,
            activity: "Starting...".to_string(),
            sub_percent: -1,
            sub_detail: String::new(),
            logs: VecDeque::with_capacity(200),
            log_path: cfg.log_file.clone(),
            log_writer,
            dry_run: cfg.dry_run,
        }
    }

    fn enter(&mut self) {
        if !self.use_tui || self.active {
            return;
        }
        let mut out = io::stdout();
        let _ = write!(out, "\x1b[?1049h\x1b[?25l\x1b[2J\x1b[H");
        let _ = out.flush();
        self.active = true;
    }

    fn exit(&mut self) {
        if !self.active {
            return;
        }
        let mut out = io::stdout();
        let _ = write!(out, "\x1b[0m\x1b[?25h\x1b[?1049l");
        let _ = out.flush();
        self.active = false;
    }

    fn log(&mut self, raw: &str) {
        let clean = strip_ansi(raw);
        if let Some(ref mut f) = self.log_writer {
            let _ = writeln!(f, "{clean}");
        }
        if self.logs.len() >= 200 {
            self.logs.pop_front();
        }
        self.logs.push_back(clean.clone());
        if !self.use_tui {
            println!("    {clean}");
        }
    }

    fn start_step(&mut self, idx: usize, activity: &str) {
        let total = self.steps.len();
        if let Some(s) = self.steps.get_mut(idx) {
            s.state = StepState::Running;
            s.started = Some(Instant::now());
            self.activity = if activity.is_empty() {
                s.name.clone()
            } else {
                activity.to_string()
            };
            self.sub_percent = -1;
            self.sub_detail.clear();
            if !self.use_tui {
                println!("==> [{}/{}] {}", idx + 1, total, s.name);
            }
        }
        self.render(true);
    }

    fn complete_step(&mut self, idx: usize, note: &str, skipped: bool) {
        if let Some(s) = self.steps.get_mut(idx) {
            if let Some(st) = s.started {
                s.elapsed = Some(st.elapsed());
            }
            s.state = if skipped {
                StepState::Skipped
            } else {
                StepState::Done
            };
            s.note = note.to_string();
            self.sub_percent = -1;
            self.sub_detail.clear();
            if !self.use_tui {
                let tag = if skipped { "SKIP" } else { "DONE" };
                if note.is_empty() {
                    println!("    [{tag}] {}", s.name);
                } else {
                    println!("    [{tag}] {} ({note})", s.name);
                }
            }
        }
        self.render(true);
    }

    fn fail_step(&mut self, idx: usize, msg: &str) {
        if let Some(s) = self.steps.get_mut(idx) {
            if let Some(st) = s.started {
                s.elapsed = Some(st.elapsed());
            }
            s.state = StepState::Failed;
        }
        self.activity = format!("FAILED: {msg}");
        self.log(&format!("ERROR: {msg}"));
        self.render(true);
    }

    fn overall_percent(&self) -> i32 {
        if self.steps.is_empty() {
            return 100;
        }
        let mut units = 0.0_f64;
        for s in &self.steps {
            match s.state {
                StepState::Done | StepState::Skipped => units += 1.0,
                StepState::Running => {
                    if self.sub_percent >= 0 {
                        units += f64::from(self.sub_percent.clamp(0, 100)) / 100.0;
                    } else {
                        units += 0.15;
                    }
                }
                StepState::Pending | StepState::Failed => {}
            }
        }
        ((units / self.steps.len() as f64) * 100.0).floor() as i32
    }

    fn render(&mut self, force: bool) {
        if !self.use_tui || !self.active {
            return;
        }
        let now = Instant::now();
        if !force && now.duration_since(self.last_render) < Duration::from_millis(80) {
            return;
        }
        self.last_render = now;
        const SPINNER: [&str; 4] = ["|", "/", "-", "\\"];
        self.spinner_idx = (self.spinner_idx + 1) % SPINNER.len();

        let (cols, rows) = term_size();
        let w = cols.max(64);
        let h = rows.max(20);
        let inner = w - 4;
        let top = format!("+{}+", "=".repeat(w - 2));
        let sep = format!("+{}+", "-".repeat(w - 2));

        let elapsed = format!("Elapsed: {}", fmt_dur(self.start.elapsed()));
        let mut buf = String::with_capacity(w * h);
        buf.push_str("\x1b[H");
        buf.push_str(&format!("\x1b[36m{top}\x1b[0m\r\n"));

        let title_max = inner.saturating_sub(elapsed.len() + 1).max(10);
        let title_fit = fit_pad(&self.title, title_max);
        let gap = inner.saturating_sub(title_fit.chars().count() + elapsed.len());
        buf.push_str(&format!(
            "\x1b[1;37m| {title_fit}{}{elapsed} |\x1b[0m\r\n",
            " ".repeat(gap)
        ));
        buf.push_str(&format!("\x1b[36m{top}\x1b[0m\r\n"));

        let pct = self.overall_percent();
        let active_step = self
            .steps
            .iter()
            .enumerate()
            .find(|(_, s)| s.state == StepState::Running)
            .map(|(i, _)| i + 1)
            .unwrap_or_else(|| {
                self.steps
                    .iter()
                    .filter(|s| matches!(s.state, StepState::Done | StepState::Skipped))
                    .count()
            });
        let bar_w = inner.saturating_sub(30).clamp(16, 40);
        let overall = format!(
            "Overall: {} {:3}%   Step {}/{}",
            fmt_bar(pct, bar_w),
            pct,
            active_step,
            self.steps.len()
        );
        buf.push_str(&format!(
            "\x1b[33m| {} |\x1b[0m\r\n",
            fit_pad(&overall, inner)
        ));
        buf.push_str(&format!("\x1b[36m{sep}\x1b[0m\r\n"));

        for (i, s) in self.steps.iter().enumerate() {
            let (badge, color, tstr) = match s.state {
                StepState::Pending => ("[  ]".to_string(), "90", String::new()),
                StepState::Done => (
                    "[OK]".to_string(),
                    "32",
                    s.elapsed.map(fmt_dur).unwrap_or_default(),
                ),
                StepState::Skipped => ("[--]".to_string(), "33", "skipped".to_string()),
                StepState::Running => (
                    format!("[{}>]", SPINNER[self.spinner_idx]),
                    "36",
                    s.started.map(|st| fmt_dur(st.elapsed())).unwrap_or_default(),
                ),
                StepState::Failed => (
                    "[!!]".to_string(),
                    "31",
                    s.elapsed.map(fmt_dur).unwrap_or_default(),
                ),
            };
            let mut label = format!("{badge} {}. {}", i + 1, s.name);
            if !s.note.is_empty() {
                label.push_str(&format!(" ({})", s.note));
            }
            let max_lbl = inner.saturating_sub(tstr.len() + 1).max(10);
            let lbl_fit = fit_pad(&label, max_lbl);
            let gap = inner.saturating_sub(lbl_fit.chars().count() + tstr.len());
            buf.push_str(&format!(
                "\x1b[{color}m| {lbl_fit}{}{tstr} |\x1b[0m\r\n",
                " ".repeat(gap)
            ));
        }

        buf.push_str(&format!("\x1b[36m{sep}\x1b[0m\r\n"));
        buf.push_str(&format!(
            "\x1b[37m| {} |\x1b[0m\r\n",
            fit_pad(&format!("Activity: {}", self.activity), inner)
        ));
        if self.sub_percent >= 0 {
            let sbar = fmt_bar(self.sub_percent, 28);
            let line = format!(
                "Progress: {sbar} {:3}%  {}",
                self.sub_percent, self.sub_detail
            );
            buf.push_str(&format!("\x1b[32m| {} |\x1b[0m\r\n", fit_pad(&line, inner)));
        } else {
            let line = if self.sub_detail.is_empty() {
                "Working..."
            } else {
                &self.sub_detail
            };
            buf.push_str(&format!("\x1b[90m| {} |\x1b[0m\r\n", fit_pad(line, inner)));
        }
        buf.push_str(&format!("\x1b[36m{sep}\x1b[0m\r\n"));

        let lhead = if self.dry_run {
            "Live output (dry run)".to_string()
        } else {
            format!("Live output (log: {})", self.log_path.display())
        };
        buf.push_str(&format!(
            "\x1b[36m| {} |\x1b[0m\r\n",
            fit_pad(&lhead, inner)
        ));

        let header_rows = 10 + self.steps.len();
        let log_rows = h.saturating_sub(header_rows + 1).max(2);
        let start = self.logs.len().saturating_sub(log_rows);
        for r in 0..log_rows {
            if let Some(line) = self.logs.get(start + r) {
                let txt = format!("> {line}");
                buf.push_str(&format!("\x1b[37m| {} |\x1b[0m\r\n", fit_pad(&txt, inner)));
            } else {
                buf.push_str(&format!("| {} |\r\n", " ".repeat(inner)));
            }
        }
        buf.push_str(&format!("\x1b[36m{top}\x1b[0m"));

        let mut out = io::stdout();
        let _ = out.write_all(buf.as_bytes());
        let _ = out.flush();
    }
}

impl Drop for Tui {
    fn drop(&mut self) {
        self.exit();
    }
}

fn term_size() -> (usize, usize) {
    if let (Ok(c), Ok(r)) = (env::var("COLUMNS"), env::var("LINES")) {
        if let (Ok(cw), Ok(rh)) = (c.parse::<usize>(), r.parse::<usize>()) {
            if cw >= 40 && rh >= 12 {
                return (cw, rh);
            }
        }
    }
    if let Ok(out) = Command::new("stty").arg("size").stderr(Stdio::null()).output() {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout);
            let mut it = s.split_whitespace();
            if let (Some(r), Some(c)) = (it.next(), it.next()) {
                if let (Ok(rh), Ok(cw)) = (r.parse::<usize>(), c.parse::<usize>()) {
                    if cw >= 40 && rh >= 12 {
                        return (cw, rh);
                    }
                }
            }
        }
    }
    (96, 28)
}

fn fmt_dur(d: Duration) -> String {
    let s = d.as_secs();
    let h = s / 3600;
    let m = (s % 3600) / 60;
    let rem = s % 60;
    if h > 0 {
        format!("{h:02}:{m:02}:{rem:02}")
    } else {
        format!("{m:02}:{rem:02}")
    }
}

fn fmt_bar(pct: i32, width: usize) -> String {
    let p = pct.clamp(0, 100) as usize;
    let filled = ((p * width) + 50) / 100;
    let filled = filled.min(width);
    format!("[{}{}]", "#".repeat(filled), "-".repeat(width - filled))
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for ch in chars.by_ref() {
                    if ('@'..='~').contains(&ch) {
                        break;
                    }
                }
            }
            continue;
        }
        if c == '\r' || c == '\0' {
            continue;
        }
        if c == '\t' {
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    out
}

fn fit_pad(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        let mut res = s.to_string();
        res.push_str(&" ".repeat(max_chars - chars.len()));
        res
    } else if max_chars > 3 {
        let mut res: String = chars[..max_chars - 3].iter().collect();
        res.push_str("...");
        res
    } else {
        chars[..max_chars].iter().collect()
    }
}

fn run_streamed<F>(
    tui: &mut Tui,
    mut cmd: Command,
    mut on_line: F,
) -> Result<(), String>
where
    F: FnMut(&str, &mut Tui),
{
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn command: {e}"))?;

    let queue: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
    let mut readers = Vec::new();

    if let Some(stdout) = child.stdout.take() {
        let q = Arc::clone(&queue);
        readers.push(thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines().map_while(Result::ok) {
                if let Ok(mut guard) = q.lock() {
                    guard.push_back(line);
                }
            }
        }));
    }
    if let Some(stderr) = child.stderr.take() {
        let q = Arc::clone(&queue);
        readers.push(thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines().map_while(Result::ok) {
                if let Ok(mut guard) = q.lock() {
                    guard.push_back(line);
                }
            }
        }));
    }

    let status = loop {
        let mut drained = false;
        loop {
            let next = queue.lock().ok().and_then(|mut g| g.pop_front());
            match next {
                Some(line) => {
                    drained = true;
                    on_line(&line, tui);
                }
                None => break,
            }
        }
        tui.render(false);
        if let Some(st) = child
            .try_wait()
            .map_err(|e| format!("wait error: {e}"))?
        {
            break st;
        }
        if !drained {
            thread::sleep(Duration::from_millis(60));
        }
    };

    for h in readers {
        let _ = h.join();
    }
    while let Some(line) = queue.lock().ok().and_then(|mut g| g.pop_front()) {
        on_line(&line, tui);
    }
    tui.render(true);

    if !status.success() {
        return Err(format!("command exited with {status}"));
    }
    Ok(())
}

fn nix_cmd(no_sandbox: bool, jobs: Option<usize>) -> Command {
    let mut cmd = Command::new("nix");
    cmd.args(["--extra-experimental-features", "nix-command flakes"]);
    if no_sandbox {
        cmd.args(["--option", "sandbox", "false"]);
    }
    if let Some(j) = jobs {
        let js = j.to_string();
        cmd.args(["--max-jobs", &js, "--cores", &js]);
        cmd.env("CARGO_BUILD_JOBS", &js);
    }
    cmd
}

fn git_or_nix_cmd(no_sandbox: bool, jobs: Option<usize>, args: &[&str]) -> Command {
    let has_git = Command::new("git")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if has_git {
        let mut cmd = Command::new("git");
        cmd.args(args);
        cmd
    } else {
        let mut cmd = nix_cmd(no_sandbox, jobs);
        cmd.args(["shell", "nixpkgs#git", "-c", "git"]);
        cmd.args(args);
        cmd
    }
}

fn prompt_yes_no(question: &str, default_yes: bool) -> bool {
    let hint = if default_yes { "[Y/n]" } else { "[y/N]" };
    print!("{question} {hint} ");
    let _ = io::stdout().flush();
    let mut line = String::new();
    if io::stdin().read_line(&mut line).is_err() {
        return default_yes;
    }
    let ans = line.trim().to_ascii_lowercase();
    if ans.is_empty() {
        default_yes
    } else {
        ans == "y" || ans == "yes"
    }
}

fn measure_disk_usage(paths: &[&Path]) -> Vec<String> {
    let existing: Vec<&Path> = paths.iter().copied().filter(|p| p.exists()).collect();
    if existing.is_empty() {
        return Vec::new();
    }
    let mut cmd = Command::new("du");
    cmd.arg("-sh");
    for p in existing {
        cmd.arg(p);
    }
    match cmd.output() {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

fn parse_args() -> Result<Config, String> {
    let default_repo = env::var("HOME")
        .map(|h| PathBuf::from(h).join("Civ3Renderer"))
        .unwrap_or_else(|_| PathBuf::from("/work/Civ3Renderer"));
    let default_log = env::temp_dir().join("civ3r-setup.log");

    let mut cfg = Config {
        host_os: env::consts::OS.to_string(),
        backend: "native".to_string(),
        target: match env::consts::OS {
            "macos" => "macos".to_string(),
            "windows" => "windows".to_string(),
            _ => "linux".to_string(),
        },
        package_format: "bundle".to_string(),
        repo_url: "https://github.com/sirati/Civ3Renderer.git".to_string(),
        branch: "master".to_string(),
        repo_dir: default_repo,
        action_file: None,
        log_file: default_log,
        jobs: None,
        saved_build_prog: None,
        no_sandbox: false,
        yes: false,
        no_tui: false,
        dry_run: false,
    };

    let args: Vec<String> = env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        let mut take_val = |flag: &str| -> Result<String, String> {
            i += 1;
            args.get(i)
                .cloned()
                .ok_or_else(|| format!("{flag} requires a value"))
        };
        match a.as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: civ3r-setup [options]\n\
                     \n\
                     Shared Civ3Renderer setup & compilation TUI (runs inside Docker, NixOS-WSL, Linux, or macOS).\n\
                     \n\
                     Options:\n\
                       --host-os windows|macos|linux     Host OS calling this helper\n\
                       --backend docker|nixos-wsl|native Build environment backend\n\
                       --target windows|macos|linux      Build target variant\n\
                       --package-format bundle|deb       Output format (deb supported for linux)\n\
                       --repo-url URL                    Git repository URL\n\
                       --branch NAME                     Git branch to build (default: master)\n\
                       --repo-dir DIR                    Checkout directory inside build env\n\
                       --action-file PATH                Write host actions (key=value) to PATH\n\
                       --log-file PATH                   Save build log to PATH\n\
                       --jobs N                          Limit Nix and Cargo to N CPU cores/jobs\n\
                       --saved-build-prog PATH           Run a pre-evaluated Nix build program directly\n\
                       --no-sandbox                      Pass --option sandbox false to nix\n\
                       --yes                             Skip interactive post-build prompts\n\
                       --no-tui                          Plain scrolling output\n\
                       --dry-run                         Simulate all build stages"
                );
                std::process::exit(0);
            }
            "--host-os" => cfg.host_os = take_val("--host-os")?,
            "--backend" => cfg.backend = take_val("--backend")?,
            "--target" => cfg.target = take_val("--target")?,
            "--package-format" => cfg.package_format = take_val("--package-format")?,
            "--repo-url" => cfg.repo_url = take_val("--repo-url")?,
            "--branch" => cfg.branch = take_val("--branch")?,
            "--repo-dir" => cfg.repo_dir = PathBuf::from(take_val("--repo-dir")?),
            "--action-file" => cfg.action_file = Some(PathBuf::from(take_val("--action-file")?)),
            "--log-file" => cfg.log_file = PathBuf::from(take_val("--log-file")?),
            "--jobs" => {
                let raw = take_val("--jobs")?;
                let parsed: usize = raw
                    .parse()
                    .map_err(|_| format!("--jobs expects a positive integer, got '{raw}'"))?;
                if parsed == 0 {
                    return Err("--jobs must be at least 1".to_string());
                }
                cfg.jobs = Some(parsed);
            }
            "--saved-build-prog" => {
                cfg.saved_build_prog = Some(PathBuf::from(take_val("--saved-build-prog")?))
            }
            "--no-sandbox" => cfg.no_sandbox = true,
            "--yes" | "-y" => cfg.yes = true,
            "--no-tui" => cfg.no_tui = true,
            "--dry-run" => cfg.dry_run = true,
            other => return Err(format!("unknown argument '{other}' (see --help)")),
        }
        i += 1;
    }

    if cfg.backend == "docker" {
        cfg.no_sandbox = true;
    }
    Ok(cfg)
}

fn main() {
    let cfg = match parse_args() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("civ3r-setup: {e}");
            std::process::exit(2);
        }
    };

    let want_deb = cfg.target == "linux" && cfg.package_format == "deb";
    let mut step_names = vec![
        "Verify Nix & enable flakes".to_string(),
        "Clone / update Civ3Renderer".to_string(),
        format!("Compile Civ3Renderer ({})", cfg.target),
    ];
    if want_deb {
        step_names.push("Package Linux .deb installer".to_string());
    }
    step_names.push("Measure disk usage & prepare host handoff".to_string());

    let mut tui = Tui::new(&cfg, step_names);
    tui.enter();

    let run_result: Result<(String, String, Vec<String>), (usize, String)> = (|| {
        // Step 0: Verify Nix & flakes
        tui.start_step(0, "Checking Nix installation and flake configuration...");
        if cfg.dry_run {
            tui.log("[dry-run] Would configure ~/.config/nix/nix.conf and run nix --version.");
            thread::sleep(Duration::from_millis(180));
            tui.complete_step(0, "dry-run", false);
        } else {
            if let Ok(home) = env::var("HOME") {
                let conf_dir = PathBuf::from(home).join(".config/nix");
                let _ = fs::create_dir_all(&conf_dir);
                let conf = conf_dir.join("nix.conf");
                let cur = fs::read_to_string(&conf).unwrap_or_default();
                if !cur.contains("experimental-features") {
                    let mut extra = String::from("experimental-features = nix-command flakes\n");
                    if cfg.no_sandbox {
                        extra.push_str("sandbox = false\n");
                    }
                    let _ = OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&conf)
                        .and_then(|mut f| f.write_all(extra.as_bytes()));
                }
            }
            let mut cmd = nix_cmd(cfg.no_sandbox, cfg.jobs);
            cmd.arg("--version");
            run_streamed(&mut tui, cmd, |line, t| t.log(line)).map_err(|e| (0, e))?;
            if let Some(j) = cfg.jobs {
                tui.log(&format!("Parallelism restricted to {j} CPU core(s)/job(s)."));
            }
            tui.complete_step(0, "flakes ready", false);
        }

        // Step 1: Clone / update Civ3Renderer
        tui.start_step(
            1,
            &format!("Fetching Civ3Renderer into {}...", cfg.repo_dir.display()),
        );
        if cfg.dry_run {
            tui.log(&format!(
                "[dry-run] Would clone/update {} (branch {}) into {}",
                cfg.repo_url,
                cfg.branch,
                cfg.repo_dir.display()
            ));
            thread::sleep(Duration::from_millis(180));
            tui.complete_step(1, "dry-run", false);
        } else if cfg.repo_dir.join(".git").exists() {
            let repo_str = cfg.repo_dir.to_string_lossy().to_string();
            let fetch = git_or_nix_cmd(
                cfg.no_sandbox,
                cfg.jobs,
                &["-C", &repo_str, "fetch", "origin", &cfg.branch],
            );
            run_streamed(&mut tui, fetch, |line, t| t.log(line)).map_err(|e| (1, e))?;
            let status_out = git_or_nix_cmd(
                cfg.no_sandbox,
                cfg.jobs,
                &["-C", &repo_str, "status", "--porcelain"],
            )
            .output()
            .map_err(|e| (1, format!("git status failed: {e}")))?;
            if status_out.stdout.is_empty() {
                let target_ref = format!("origin/{}", cfg.branch);
                let co = git_or_nix_cmd(
                    cfg.no_sandbox,
                    cfg.jobs,
                    &["-C", &repo_str, "checkout", "-B", &cfg.branch, &target_ref],
                );
                run_streamed(&mut tui, co, |line, t| t.log(line)).map_err(|e| (1, e))?;
            } else {
                tui.log("Working tree has local changes; keeping existing checkout.");
            }
            tui.complete_step(1, &cfg.branch, false);
        } else {
            if let Some(parent) = cfg.repo_dir.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let repo_str = cfg.repo_dir.to_string_lossy().to_string();
            let clone = git_or_nix_cmd(
                cfg.no_sandbox,
                cfg.jobs,
                &["clone", "--branch", &cfg.branch, &cfg.repo_url, &repo_str],
            );
            run_streamed(&mut tui, clone, |line, t| t.log(line)).map_err(|e| (1, e))?;
            tui.complete_step(1, &cfg.branch, false);
        }

        // Step 2: Compile Civ3Renderer
        let build_app = format!(".#build-{}", cfg.target);
        tui.start_step(
            2,
            &format!("Running nix run {build_app} (first build takes several minutes)..."),
        );
        tui.sub_percent = 5;
        tui.sub_detail = "Evaluating Nix flake and downloading build dependencies...".to_string();
        tui.render(true);

        if cfg.dry_run {
            for (p, msg) in [
                (25, "Fetching Nix dependencies"),
                (55, "Compiling GPU shaders (SPIR-V) and native library"),
                (85, "Compiling 32-bit DLLs"),
                (100, "Bundle ready"),
            ] {
                tui.sub_percent = p;
                tui.sub_detail = msg.to_string();
                tui.log(&format!("[dry-run] {msg}"));
                tui.render(true);
                thread::sleep(Duration::from_millis(140));
            }
            tui.complete_step(2, "dry-run", false);
        } else {
            let mut cmd = if let Some(ref prog) = cfg.saved_build_prog {
                if prog.exists() {
                    tui.log(&format!("Using pre-evaluated build program: {}", prog.display()));
                    let mut c = Command::new(prog);
                    if let Some(j) = cfg.jobs {
                        c.env("CARGO_BUILD_JOBS", j.to_string());
                    }
                    c
                } else {
                    let mut c = nix_cmd(cfg.no_sandbox, cfg.jobs);
                    c.args(["run", &build_app]);
                    c
                }
            } else {
                let mut c = nix_cmd(cfg.no_sandbox, cfg.jobs);
                c.args(["run", &build_app]);
                c
            };
            cmd.current_dir(&cfg.repo_dir);
            let mut crate_count: i32 = 0;
            run_streamed(&mut tui, cmd, |line, t| {
                t.log(line);
                if line.contains("copying path '/nix/store/") || line.contains("downloading 'https://")
                {
                    if t.sub_percent < 25 {
                        t.sub_percent = 20;
                    }
                    t.sub_detail = "Fetching Nix store packages...".to_string();
                } else if line.contains("rustup") || line.contains("toolchain") {
                    if t.sub_percent < 35 {
                        t.sub_percent = 30;
                    }
                    t.sub_detail = "Installing Rust toolchain...".to_string();
                } else if line.contains("civ3-shaders") || line.contains("spirv") {
                    if t.sub_percent < 55 {
                        t.sub_percent = 50;
                    }
                    t.sub_detail = "Compiling GPU shaders (SPIR-V)...".to_string();
                } else if let Some(rest) = line.trim_start().strip_prefix("Compiling ") {
                    crate_count += 1;
                    let est = (35 + crate_count / 8).min(88);
                    if est > t.sub_percent {
                        t.sub_percent = est;
                    }
                    let name = rest.split_whitespace().next().unwrap_or(rest);
                    t.sub_detail = format!("Compiling {name} ({crate_count} crates)...");
                } else if line.contains("dist/windows")
                    || line.contains("dist/linux")
                    || line.contains("dist/macos")
                    || line.contains("bundle ready")
                {
                    t.sub_percent = 95;
                    t.sub_detail = format!("Assembling dist/{} bundle...", cfg.target);
                }
            })
            .map_err(|e| (2, e))?;
            tui.sub_percent = 100;
            tui.complete_step(2, &format!("dist/{}", cfg.target), false);
        }

        // Optional Step 3: Build Linux .deb package
        let mut artifact_rel = format!("dist/{}", cfg.target);
        let mut artifact_kind = format!("{}-bundle", cfg.target);
        let final_step_idx = if want_deb {
            tui.start_step(3, "Packaging dist/linux into a Debian .deb package...");
            if cfg.dry_run {
                tui.log("[dry-run] Would run nix run .#build-linux-deb -> dist/civ3renderer_0.1.0_amd64.deb");
                thread::sleep(Duration::from_millis(140));
                tui.complete_step(3, "dry-run", false);
            } else {
                let mut cmd = nix_cmd(cfg.no_sandbox, cfg.jobs);
                cmd.args(["run", ".#build-linux-deb"])
                    .current_dir(&cfg.repo_dir);
                run_streamed(&mut tui, cmd, |line, t| t.log(line)).map_err(|e| (3, e))?;
                tui.complete_step(3, "civ3renderer_0.1.0_amd64.deb", false);
            }
            artifact_rel = "dist/civ3renderer_0.1.0_amd64.deb".to_string();
            artifact_kind = "linux-deb".to_string();
            4
        } else {
            3
        };

        // Final step: Measure disk usage
        tui.start_step(final_step_idx, "Measuring build environment disk usage...");
        let usage = if cfg.dry_run {
            vec!["4.2G\t/nix".to_string(), "1.8G\t/work".to_string()]
        } else {
            let nix_path = Path::new("/nix");
            let work_path = Path::new("/work");
            let target_path = cfg.repo_dir.join("target");
            if cfg.backend == "docker" {
                measure_disk_usage(&[nix_path, work_path])
            } else {
                measure_disk_usage(&[nix_path, target_path.as_path()])
            }
        };
        for u in &usage {
            tui.log(&format!("Disk usage: {u}"));
        }
        tui.complete_step(final_step_idx, "ready", false);
        tui.activity = "Build completed.".to_string();
        tui.render(true);
        thread::sleep(Duration::from_millis(250));

        Ok((
            cfg.repo_dir.join(&artifact_rel).to_string_lossy().to_string(),
            artifact_kind,
            usage,
        ))
    })();

    let (artifact_path, artifact_kind, usage) = match run_result {
        Ok(v) => {
            tui.exit();
            v
        }
        Err((step_idx, err)) => {
            tui.fail_step(step_idx, &err);
            tui.exit();
            eprintln!("\nCiv3Renderer setup failed at step {}: {err}", step_idx + 1);
            if !cfg.dry_run {
                eprintln!("Full build log: {}", cfg.log_file.display());
            }
            std::process::exit(1);
        }
    };

    println!();
    println!("Civ3Renderer compilation finished.");
    println!("  Artifact: {artifact_path} ({artifact_kind})");
    if !cfg.dry_run {
        println!("  Log:      {}", cfg.log_file.display());
    }

    let mut delete_env = false;
    if cfg.backend == "docker" || cfg.backend == "nixos-wsl" {
        println!();
        println!("Build environment disk usage:");
        if usage.is_empty() {
            println!("  (size unavailable)");
        } else {
            for u in &usage {
                println!("  {u}");
            }
        }
        println!("Keeping this environment makes installing future updates ~100x faster.");
        if !cfg.yes && io::stdin().is_terminal() {
            let keep = prompt_yes_no(
                &format!("Keep the {} build environment for fast updates?", cfg.backend),
                true,
            );
            delete_env = !keep;
        }
    }

    if let Some(ref action_path) = cfg.action_file {
        if let Some(parent) = action_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let body = format!(
            "ARTIFACT_PATH={artifact_path}\n\
             ARTIFACT_KIND={artifact_kind}\n\
             DELETE_ENV={}\n",
            if delete_env { 1 } else { 0 }
        );
        if let Err(e) = fs::write(action_path, body) {
            eprintln!("Warning: could not write host action file {}: {e}", action_path.display());
        }
    }
}
