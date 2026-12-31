use serde::Serialize;
use std::collections::BTreeMap;

/// The largest OSC 7501 payload accepted, in UTF-8 bytes.
const MAX_PAYLOAD: usize = 4096;

const STATES: [&str; 6] = ["idle", "working", "blocked", "done", "error", "clear"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Record {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub state: String,
}

/// The current OSC 7501 record of each program in one terminal. Reports are applied as they arrive so a
/// snapshot carries only current records, never the history that produced them.
#[derive(Default)]
pub struct ProgramStatus {
    seen: bool,
    records: BTreeMap<Option<String>, String>,
}

impl ProgramStatus {
    /// Applies one OSC 7501 payload, with the `OSC 7501;` prefix removed. Invalid reports are ignored.
    pub fn apply(&mut self, body: &[u8]) {
        let Ok(payload) = std::str::from_utf8(body) else {
            return;
        };
        if payload.len() > MAX_PAYLOAD || payload == "?" {
            return;
        }
        let mut id = None;
        let mut state = None;
        for pair in payload.split(':') {
            let Some((key, value)) = pair.split_once('=') else {
                continue;
            };
            match key {
                "id" => id = Some(value),
                "state" => state = Some(value),
                _ => {}
            }
        }
        let Some(state) = state.filter(|state| STATES.contains(state)) else {
            return;
        };
        if id.is_some_and(|id| !valid_id(id)) {
            return;
        }
        self.seen = true;
        if state == "clear" {
            if let Some(id) = id {
                self.records.retain(|key, _| {
                    !key.as_deref().is_some_and(|key| {
                        key == id
                            || key
                                .strip_prefix(id)
                                .is_some_and(|rest| rest.starts_with('/'))
                    })
                });
            } else {
                self.records.clear();
            }
        } else {
            self.records.insert(id.map(str::to_owned), state.to_owned());
        }
    }

    /// The current records, or `None` when no report has ever been applied.
    pub fn snapshot(&self) -> Option<Vec<Record>> {
        self.seen.then(|| {
            self.records
                .iter()
                .map(|(id, state)| Record {
                    id: id.clone(),
                    state: state.clone(),
                })
                .collect()
        })
    }
}

fn valid_id(id: &str) -> bool {
    if id.is_empty() || id.len() > 128 {
        return false;
    }
    let mut segments = 0;
    for segment in id.split('/') {
        segments += 1;
        if segments > 8 || segment.is_empty() || segment.len() > 32 {
            return false;
        }
        if !segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'+' | b'-'))
        {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::{ProgramStatus, Record};

    fn record(id: Option<&str>, state: &str) -> Record {
        Record {
            id: id.map(str::to_owned),
            state: state.to_owned(),
        }
    }

    #[test]
    fn records_replace_by_id_and_root() {
        let mut status = ProgramStatus::default();
        assert_eq!(status.snapshot(), None);
        status.apply(b"state=working:id=ses_a");
        status.apply(b"state=blocked:id=ses_a:kind=permission");
        status.apply(b"state=idle");
        assert_eq!(
            status.snapshot(),
            Some(vec![record(None, "idle"), record(Some("ses_a"), "blocked")])
        );
    }

    #[test]
    fn child_clear_removes_only_its_subtree() {
        let mut status = ProgramStatus::default();
        status.apply(b"state=working:id=ses_parent");
        status.apply(b"state=working:id=ses_parent/child");
        status.apply(b"state=working:id=ses_other");
        status.apply(b"state=clear:id=ses_parent");
        assert_eq!(
            status.snapshot(),
            Some(vec![record(Some("ses_other"), "working")])
        );
    }

    #[test]
    fn root_clear_removes_every_record() {
        let mut status = ProgramStatus::default();
        status.apply(b"state=working:id=ses_a");
        status.apply(b"state=clear");
        assert_eq!(status.snapshot(), Some(vec![]));
    }

    #[test]
    fn invalid_reports_are_ignored() {
        let mut status = ProgramStatus::default();
        status.apply(b"state=mystery");
        status.apply(b"state=working:id=bad id");
        status.apply(b"?");
        assert_eq!(status.snapshot(), None);
        status.apply(b"state=working:id=ses_a");
        let mut oversized = b"state=error:id=ses_a:".to_vec();
        oversized.resize(4097, b'x');
        status.apply(&oversized);
        assert_eq!(
            status.snapshot(),
            Some(vec![record(Some("ses_a"), "working")])
        );
    }
}
