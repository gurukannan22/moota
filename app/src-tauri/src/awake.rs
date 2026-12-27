use std::fmt;

const REASON: &str = "Copying files from your phone";
const APP_NAME: &str = "Moota";
const APP_REVERSE_DOMAIN: &str = "com.moota.desktop";

// On Windows the sleep hold belongs to the thread that created it, so callers
// must create Awake on the worker thread alongside JobGuard and never send it
// to another thread.
pub struct Awake {
    _hold: Option<keepawake::KeepAwake>,
}

/// Turns a refused sleep hold into `None` and writes one line to stderr.
/// A refusal must not block backing up the phone; the computer keeps its normal
/// power settings.
pub(crate) fn unwrap_hold<T, E: fmt::Display>(result: Result<T, E>) -> Option<T> {
    match result {
        Ok(hold) => Some(hold),
        Err(err) => {
            eprintln!("Could not keep the computer awake: {err}");
            None
        }
    }
}

impl Awake {
    /// Holds off idle sleep while allowing the display to turn off and manual
    /// or lid sleep to proceed. Dropping the returned value releases the hold.
    pub fn hold() -> Self {
        Self {
            _hold: unwrap_hold(
                keepawake::Builder::default()
                    .display(false)
                    .idle(true)
                    .sleep(false)
                    .reason(REASON)
                    .app_name(APP_NAME)
                    .app_reverse_domain(APP_REVERSE_DOMAIN)
                    .create(),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwrap_hold_keeps_ok_and_ignores_refusal() {
        assert_eq!(unwrap_hold::<i32, &str>(Ok(7)), Some(7));
        assert_eq!(unwrap_hold::<i32, &str>(Err("denied")), None);
    }
}
