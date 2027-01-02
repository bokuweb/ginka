//! Windows onto other machines: how one is asked for, and what a machine's
//! entry in the settings says.
//!
//! Each machine has a window, and so a process, of its own (`docs/hosts.md`):
//! everything in a window is one daemon's, and a browser profile cannot be
//! shared by two processes anyway.

use ginka_protocol::model::MachineInfo;

/// The app's argument that names the machine its window is for.
const HOST: &str = "--host";

/// The arguments that open a window on `name`.
pub fn window_arguments(name: &str) -> [String; 2] {
    [HOST.to_string(), name.to_string()]
}

/// Which machine the app was started for, from its arguments; `None` is this
/// one. Anything else is ignored: a desktop passes arguments of its own.
pub fn requested(arguments: impl IntoIterator<Item = String>) -> Option<String> {
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        if argument == HOST {
            return arguments.next();
        }
        if let Some(name) = argument.strip_prefix("--host=") {
            return Some(name.to_string());
        }
    }
    None
}

/// What is known about whether a machine answers.
#[derive(Debug, Clone, PartialEq)]
pub enum Check {
    /// It has been asked.
    Asking,
    /// It answered with what it has.
    Reached(MachineInfo),
    /// It could not be reached, and why.
    Failed(String),
}

impl Check {
    /// The line under the machine's name.
    pub fn line(&self) -> String {
        match self {
            Self::Asking => rust_i18n::t!("settings.hosts.checking").to_string(),
            Self::Reached(machine) => machine.summary(),
            Self::Failed(why) => why.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_asked_for_is_the_window_opened() {
        let asked = window_arguments("gaming-pc");
        assert_eq!(requested(asked).as_deref(), Some("gaming-pc"));
        assert_eq!(requested(["--host=pc".to_string()]).as_deref(), Some("pc"));
        assert_eq!(requested(["-psn_0_1234".to_string()]), None);
        assert_eq!(requested(["--host".to_string()]), None);
    }
}
