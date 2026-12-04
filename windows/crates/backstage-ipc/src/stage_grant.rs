use serde::{Deserialize, Serialize};

pub(crate) const STARTUP_MS: u64 = 3_500;
const STAGE_PROTOCOL_VERSION: u32 = 4;
const FILETIME_TICKS_PER_MS: u64 = 10_000;
const STARTUP_TICKS: u64 = STARTUP_MS * FILETIME_TICKS_PER_MS;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Grant {
    pub version: u32,
    pub run: String,
    pub parent_pid: u32,
    pub parent_birth: u64,
    pub child_pid: u32,
    pub child_birth: u64,
    pub child_session: u32,
    pub child_logon: u64,
    pub issued: u64,
    pub expires: u64,
    pub owned_window_capture: bool,
}

#[cfg(windows)]
impl Grant {
    pub fn new(
        run: String,
        parent_pid: u32,
        parent_birth: u64,
        child_session: u32,
        child_logon: u64,
        now: u64,
    ) -> Option<Self> {
        Some(Self {
            version: STAGE_PROTOCOL_VERSION,
            run,
            parent_pid,
            parent_birth,
            child_pid: 0,
            child_birth: 0,
            child_session,
            child_logon,
            issued: now,
            expires: now.checked_add(STARTUP_TICKS)?,
            owned_window_capture: false,
        })
    }
}

impl Grant {
    pub fn authorizes(&self, run: &str, child_pid: u32, child_birth: u64, now: u64) -> bool {
        self.version == STAGE_PROTOCOL_VERSION
            && valid_run(run)
            && self.run == run
            && self.parent_pid != 0
            && self.parent_birth != 0
            && child_pid != 0
            && child_pid != self.parent_pid
            && self.child_pid == child_pid
            && self.child_birth == child_birth
            && self.child_session != 0
            && self.child_session != u32::MAX
            && self.child_logon != 0
            && self.child_logon <= i64::MAX as u64
            && self.issued >= self.parent_birth
            && self.issued >= self.child_logon
            && self.expires.checked_sub(self.issued) == Some(STARTUP_TICKS)
            && (self.issued..self.expires).contains(&now)
            && (self.issued..=now).contains(&child_birth)
    }
}

pub(crate) fn valid_run(run: &str) -> bool {
    run.len() == 32
        && run
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_grant_requires_exact_run_and_live_parent_and_child_times() {
        let issued = 10 * STARTUP_TICKS;
        let pid = 73;
        let run = "00112233445566778899aabbccddeeff";
        let mut grant = Grant {
            version: STAGE_PROTOCOL_VERSION,
            run: run.into(),
            parent_pid: 43,
            parent_birth: issued - 10_000,
            child_pid: pid,
            child_birth: issued,
            child_session: 2,
            child_logon: issued - 1_000,
            issued,
            expires: issued + STARTUP_TICKS,
            owned_window_capture: false,
        };
        assert!(grant.authorizes(run, pid, issued, issued));
        grant.version = 3;
        assert!(!grant.authorizes(run, pid, issued, issued));
        grant.version = STAGE_PROTOCOL_VERSION;
        assert!(!grant.authorizes(run, pid, issued, grant.expires));
        assert!(!grant.authorizes(run, pid, grant.child_logon - 1, issued));
        assert!(!grant.authorizes(run, pid, issued + 1, issued));
        assert!(!grant.authorizes("00112233445566778899aabbccddeefe", pid, issued, issued));
        assert!(!grant.authorizes(r"..\stage", pid, issued, issued));
        assert!(!grant.authorizes(run, pid + 1, issued, issued));
        grant.child_birth = issued - 1;
        assert!(!grant.authorizes(run, pid, grant.child_birth, issued));
        grant.child_birth = issued;
        grant.child_session = u32::MAX;
        assert!(!grant.authorizes(run, pid, issued, issued));
    }
}
