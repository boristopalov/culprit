use anyhow::{Context, Result, bail};
use culprit_core::DATA_DIR;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, chown},
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

const LABEL: &str = "dev.culprit.recorder";
/// A root-owned copy: launchd must not run a binary your user can replace.
pub const BINARY: &str = "/Library/PrivilegedHelperTools/dev.culprit.recorder";
const PLIST: &str = "/Library/LaunchDaemons/dev.culprit.recorder.plist";
pub const LOG: &str = "/Library/Logs/Culprit.log";
const ADMIN: u32 = 80;

fn plist() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key><array><string>{BINARY}</string><string>record</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>30</integer>
  <key>Nice</key><integer>5</integer>
  <key>StandardErrorPath</key><string>{LOG}</string>
</dict>
</plist>
"#
    )
}

fn launchctl(args: &[&str], quiet: bool) -> Result<bool> {
    let mut c = Command::new("/bin/launchctl");
    c.args(args);
    if quiet {
        c.stdout(Stdio::null()).stderr(Stdio::null());
    }
    Ok(c.status().context("running launchctl")?.success())
}

fn stop() -> Result<()> {
    let target = format!("system/{LABEL}");
    launchctl(&["bootout", &target], true)?;
    // bootout returns before the recorder has saved and exited.
    for _ in 0..50 {
        if !launchctl(&["print", &target], true)? {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    bail!("the running recorder did not stop")
}

pub fn install() -> Result<()> {
    super::require_root("install")?;
    stop()?;
    fs::create_dir_all(DATA_DIR)?;
    chown(DATA_DIR, Some(0), Some(ADMIN))?;
    fs::set_permissions(DATA_DIR, fs::Permissions::from_mode(0o750))?;

    fs::create_dir_all(Path::new(BINARY).parent().expect("absolute path"))?;
    // Replace rather than overwrite: macOS caches signatures per file.
    let tmp = format!("{BINARY}.new");
    fs::copy(std::env::current_exe()?, &tmp).context("copying the recorder")?;
    chown(&tmp, Some(0), Some(0))?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
    fs::rename(&tmp, BINARY)?;

    fs::write(PLIST, plist())?;
    chown(PLIST, Some(0), Some(0))?;
    fs::set_permissions(PLIST, fs::Permissions::from_mode(0o644))?;
    if !launchctl(&["bootstrap", "system", PLIST], false)? {
        bail!("launchd refused to start the recorder; see {LOG}");
    }
    println!("Recording. The first results appear within a minute.\n");
    println!("Recommended: let it measure protected folders such as Mail and Photos.");
    println!("  System Settings > Privacy & Security > Full Disk Access > +");
    println!("  Press Cmd-Shift-G and enter {BINARY}");
    println!("  Then run: sudo launchctl kickstart -k system/{LABEL}");
    Ok(())
}

pub fn uninstall(purge: bool) -> Result<()> {
    super::require_root("uninstall")?;
    stop()?;
    for f in [PLIST, BINARY] {
        if Path::new(f).exists() {
            fs::remove_file(f).with_context(|| format!("removing {f}"))?;
        }
    }
    if purge {
        if Path::new(DATA_DIR).exists() {
            fs::remove_dir_all(DATA_DIR)?;
        }
        let _ = fs::remove_file(LOG);
        println!("Recorder and history removed.");
    } else {
        println!("Recorder removed. History is still in {DATA_DIR}; add --purge to delete it.");
    }
    Ok(())
}
