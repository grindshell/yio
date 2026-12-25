//! The command tree a `yio.md` file is interpreted into.

use std::path::PathBuf;

/// One command. The root of the tree is the file itself; its subcommands are
/// the H2 headings, theirs the H3 headings, and so on.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Command {
    pub name: String,
    /// Blockquote text.
    pub short_help: Option<String>,
    /// Paragraph text, shown with `--verbose`.
    pub long_help: Option<String>,
    pub params: Vec<Param>,
    /// The name of the `[...NAME]` argument, which takes every argument left
    /// over once `params` are filled. A command that has one has no optional
    /// arguments and no subcommands.
    pub rest: Option<String>,
    pub flags: Vec<Flag>,
    /// Bodies of the code blocks, in order. Each runs in its own bash process.
    /// A command without any only groups subcommands.
    pub scripts: Vec<String>,
    /// For each of `scripts`, the line of its `yio.md` that its first line
    /// is on, counting from 1.
    pub lines: Vec<usize>,
    pub subcommands: Vec<Command>,
    /// Directory of the `yio.md` that defines the command, relative to the
    /// current directory, and where its scripts run. `None` for the current
    /// directory; set for commands that come from an embedded file.
    pub dir: Option<PathBuf>,
}

impl Command {
    pub fn root() -> Self {
        Command {
            name: "yio".to_string(),
            ..Command::default()
        }
    }

    /// The command's own flag spelled `-c`. It shadows a built-in with the
    /// same spelling.
    pub fn short_flag(&self, c: char) -> Option<&Flag> {
        self.flags.iter().find(|flag| flag.short == Some(c))
    }

    /// The command's own flag spelled `--name`. It shadows a built-in with
    /// the same spelling.
    pub fn long_flag(&self, name: &str) -> Option<&Flag> {
        self.flags.iter().find(|flag| flag.long.as_deref() == Some(name))
    }

    /// The heading's arguments as they are written: `(A) [B]` or
    /// `(A) [...REST]`. Empty when there are none.
    pub fn signature(&self) -> String {
        let params = self.params.iter().map(|param| match param.required {
            true => format!("({})", param.name),
            false => format!("[{}]", param.name),
        });
        let rest = self.rest.iter().map(|name| format!("[...{name}]"));
        params.chain(rest).collect::<Vec<_>>().join(" ")
    }
}

/// A positional argument that takes one value: `(NAME)` is required,
/// `[NAME]` is optional.
#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub name: String,
    pub required: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum FlagType {
    #[default]
    String,
    Boolean,
}

/// A named flag from a `**FLAGS**` list.
#[derive(Debug, Clone, PartialEq)]
pub struct Flag {
    /// Environment variable the value is injected under.
    pub name: String,
    pub short: Option<char>,
    pub long: Option<String>,
    pub ty: FlagType,
    pub default: Option<String>,
    pub description: Option<String>,
    /// Whether the flag has to be given on the command line. A required
    /// flag has no default, since it would never be used.
    pub required: bool,
}

impl Flag {
    /// The flag as it is typed: its long form when it has one, its short
    /// form otherwise.
    pub fn label(&self) -> String {
        match (&self.long, self.short) {
            (Some(long), _) => format!("--{long}"),
            (None, Some(short)) => format!("-{short}"),
            (None, None) => self.name.clone(),
        }
    }

    /// The flag as a usage line shows it: `--yes`, or `--port <PORT>` for
    /// one that takes a value.
    pub fn usage(&self) -> String {
        match self.ty {
            FlagType::Boolean => self.label(),
            FlagType::String => format!("{} <{}>", self.label(), self.name),
        }
    }
}

/// Flags every command accepts. A command's own flags are looked up first, so
/// a `yio.md` can override any of these.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Builtin {
    Help,
    Verbose,
    Version,
    Cache,
    RemoveCache,
    DryRun,
}

impl Builtin {
    pub const ALL: [Builtin; 6] = [
        Builtin::Help,
        Builtin::Verbose,
        Builtin::Version,
        Builtin::Cache,
        Builtin::RemoveCache,
        Builtin::DryRun,
    ];

    pub fn env_name(self) -> &'static str {
        match self {
            Builtin::Help => "YIO_HELP",
            Builtin::Verbose => "YIO_VERBOSE",
            Builtin::Version => "YIO_VERSION",
            Builtin::Cache => "YIO_CACHE",
            Builtin::RemoveCache => "YIO_REMOVE_CACHE",
            Builtin::DryRun => "YIO_DRY_RUN",
        }
    }

    pub fn short(self) -> Option<char> {
        match self {
            Builtin::Help => Some('h'),
            Builtin::Verbose => Some('V'),
            Builtin::Version => Some('v'),
            Builtin::Cache | Builtin::RemoveCache | Builtin::DryRun => None,
        }
    }

    pub fn long(self) -> &'static str {
        match self {
            Builtin::Help => "help",
            Builtin::Verbose => "verbose",
            Builtin::Version => "version",
            Builtin::Cache => "cache",
            Builtin::RemoveCache => "remove-cache",
            Builtin::DryRun => "dry-run",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Builtin::Help => "Show help for a command",
            Builtin::Verbose => "Show verbose help text",
            Builtin::Version => "Print the yio version",
            Builtin::Cache => "Write the interpreted yio.md to .yio/cache.yio",
            Builtin::RemoveCache => "Remove .yio/cache.yio",
            Builtin::DryRun => "Show what a command would run, without running it",
        }
    }
}

/// Checks that `name` can be injected into a script's environment under
/// exactly that name on every platform.
///
/// Windows treats environment variable names as case-insensitive, so two
/// names that differ only by case would silently become one variable there.
/// Names are therefore compared ignoring case everywhere, which keeps a
/// `yio.md` behaving the same on all platforms.
pub fn check_var_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let valid = matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !valid {
        return Err(format!(
            "`{name}` is not a valid name; it must work as an environment variable"
        ));
    }
    // See `run.rs`: yio sets WSLENV itself, which would discard the value.
    if name.eq_ignore_ascii_case("WSLENV") {
        return Err(format!(
            "`{name}` is reserved; yio sets WSLENV to forward variables to WSL"
        ));
    }
    // Using a built-in's exact name overrides it, which is allowed.
    for builtin in Builtin::ALL {
        let reserved = builtin.env_name();
        if name != reserved && name.eq_ignore_ascii_case(reserved) {
            return Err(same_ignoring_case(name, reserved));
        }
    }
    // On Windows `path` and `PATH` are one variable, and the bash of Git
    // for Windows knows these three in upper case only: the script would
    // find `$path` empty, and its `PATH` replaced.
    for upper in ["PATH", "TEMP", "TMP"] {
        if name != upper && name.eq_ignore_ascii_case(upper) {
            return Err(format!(
                "`{name}` differs from `{upper}` only by case; on Windows they are one variable, which bash there knows as `{upper}`"
            ));
        }
    }
    if WINDOWS_OWN.iter().any(|own| name.eq_ignore_ascii_case(own)) {
        return Err(format!(
            "`{name}` is reserved; Windows sets it for every program, and a script there would not get the value"
        ));
    }
    Ok(())
}

/// Variables that Windows sets for every program and that a script there
/// cannot be given a value of its own for, in any case: Windows puts its
/// own value back, or the bash of Git for Windows renames the variable, or
/// the WSL launcher does not start without the real one.
const WINDOWS_OWN: [&str; 6] =
    ["SYSTEMROOT", "SYSTEMDRIVE", "WINDIR", "COMSPEC", "PROGRAMFILES", "COMMONPROGRAMFILES"];

/// The error for a name that clashes with `existing` once case is ignored.
pub fn same_ignoring_case(name: &str, existing: &str) -> String {
    format!(
        "`{name}` differs from `{existing}` only by case; variable names must be unique ignoring case"
    )
}

pub fn is_boolean(s: &str) -> bool {
    s == "true" || s == "false"
}
