//! Which program a process belongs to, in terms people recognise.

use culprit_core::store::ProcInfo;

/// Groups helpers under their app: "Google Chrome Helper (Renderer)" is Chrome.
pub fn identify(exe: &str, comm: &str, pid: i32) -> ProcInfo {
    if let Some(i) = exe.find(".app/") {
        let path = &exe[..i + 4];
        let name = path.rsplit('/').next().unwrap_or(path).trim_end_matches(".app");
        return ProcInfo { path: path.into(), name: name.into(), pid };
    }
    if exe.is_empty() {
        let name = if comm.is_empty() { "unknown" } else { comm };
        return ProcInfo { path: name.into(), name: name.into(), pid };
    }
    ProcInfo { path: exe.into(), name: exe.rsplit('/').next().unwrap_or(exe).into(), pid }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names() {
        let chrome = "/Applications/Google Chrome.app/Contents/Frameworks/X.framework/Helpers/Google Chrome Helper.app/Contents/MacOS/Google Chrome Helper";
        let p = identify(chrome, "", 5);
        assert_eq!((p.name.as_str(), p.path.as_str()), ("Google Chrome", "/Applications/Google Chrome.app"));
        assert_eq!(identify("/usr/bin/git", "git", 1).name, "git");
        assert_eq!(identify("", "kernel_task", 0).path, "kernel_task");
    }
}
