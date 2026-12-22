pub mod doctor;
pub mod install;
pub mod recorder;
mod sys;

pub fn require_root(what: &str) -> anyhow::Result<()> {
    // SAFETY: always succeeds.
    if unsafe { libc::geteuid() } != 0 {
        anyhow::bail!("{what} needs root. Run: sudo culprit {what}");
    }
    Ok(())
}
