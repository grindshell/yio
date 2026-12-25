//! Runs bash.

use std::borrow::Cow;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, ExitCode};

/// The environment variable that names the bash to run, for when the first
/// one on `PATH` is not the one wanted.
pub const BASH_VAR: &str = "YIO_BASH";

/// Something for bash to run.
#[derive(Clone, Copy)]
pub enum Script<'a> {
    /// The text of a script.
    Text(&'a str),
    /// A script file, relative to the directory it runs in, and the
    /// arguments it is given as `$1`, `$2`, and so on.
    File(&'a str, &'a [String]),
    /// The text of a script file that bash could not run as it is stored,
    /// then the file's name, which the script sees as `$0`, and its
    /// arguments.
    Named(&'a str, &'a str, &'a [String]),
}

/// Runs each script in its own bash process, in order, adding `env` to the
/// inherited environment. Nothing a script does to its shell carries over to
/// the next one. Stops at the first script that fails and returns its exit
/// code.
///
/// The scripts run in `dir` when it is given, and in the current directory
/// otherwise.
///
/// `list` is the name and values of a `[...NAME]` argument. Each script
/// sees it as a bash array of that name.
pub fn run(
    scripts: &[String],
    env: &[(&str, String)],
    list: Option<(&str, &[String])>,
    dir: Option<&Path>,
) -> Result<ExitCode, String> {
    let array = list.map(|(name, values)| array(name, values));
    // The last script that gives bash anything to do.
    let last = scripts.iter().rposition(|script| !is_idle(script));
    for (i, script) in scripts.iter().enumerate() {
        if is_idle(script) {
            continue;
        }
        // The assignment goes on the script's first line, so that the line
        // numbers in bash's error messages still match the code block.
        let script = match &array {
            Some(array) => Cow::Owned(format!("{array}; {script}")),
            None => Cow::Borrowed(script.as_str()),
        };
        let script = Script::Text(&script);
        let code = if Some(i) == last { run_last(script, env, dir)? } else { run_one(script, env, dir)? };
        if code != 0 {
            return Ok(ExitCode::from(code));
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// What `run` would do, written out instead of done, for `--dry-run`: the
/// variables the scripts would be given, then each script with where it is
/// from. `title` is the command, such as `yio build`, and `file` the
/// `yio.md` that defines it. `lines` has the line each script starts on.
///
/// What comes out is itself bash, so a script can be read with the values
/// it would see, or pasted into a shell to step through it.
pub fn plan(
    title: &str,
    file: &str,
    scripts: &[String],
    lines: &[usize],
    vars: &[(&str, String)],
    list: Option<(&str, &[String])>,
) -> String {
    let mut out = format!("# Dry run of `{title}`: nothing below has been run.\n");
    for (name, value) in vars {
        out.push_str(&format!("{name}={}\n", quote(value)));
    }
    if let Some((name, values)) = list {
        out.push_str(&array(name, values));
        out.push('\n');
    }
    for (script, line) in scripts.iter().zip(lines) {
        let idle = if is_idle(script) { ": only comments, so bash is not started" } else { "" };
        out.push_str(&format!("\n# {file}, line {line}{idle}\n"));
        out.push_str(script.trim_end_matches('\n'));
        out.push('\n');
    }
    out
}

/// Whether a script gives bash nothing to do: every line is blank or a
/// comment. Bash would start, do nothing, and exit with zero, so it is not
/// started.
///
/// This is the code block of a command that a plugin answers. The command
/// needs a block to be runnable, the plugin has already shown the result,
/// and starting bash would be most of what the command costs.
pub fn is_idle(script: &str) -> bool {
    // Bash takes only spaces and tabs as blanks before a `#`.
    script.lines().all(|line| {
        let line = line.trim_start_matches([' ', '\t']);
        line.is_empty() || line.starts_with('#')
    })
}

/// The bash statement that makes `name` an array holding `values`.
///
/// A list cannot travel as an environment variable, which holds one string,
/// so it is written into the script instead. Assigning it also replaces any
/// variable of that name inherited from the calling shell.
pub fn array(name: &str, values: &[String]) -> String {
    let words: Vec<String> = values.iter().map(|value| quote(value)).collect();
    format!("{name}=({})", words.join(" "))
}

/// The bash statement that gives each variable of `env` its value and
/// exports it, or nothing when there are no variables.
///
/// This is how the variables reach a script under the WSL launcher. See
/// `wsl::stated`.
#[cfg(any(windows, test))]
fn exports(env: &[(&str, String)]) -> Option<String> {
    if env.is_empty() {
        return None;
    }
    let words: Vec<String> = env.iter().map(|(name, value)| format!("{name}={}", quote(value))).collect();
    Some(format!("export {}", words.join(" ")))
}

/// `text` as a single-quoted POSIX shell word, which the shell takes
/// literally whatever it contains.
pub fn quote(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('\'');
    for c in text.chars() {
        match c {
            '\'' => quoted.push_str("'\\''"),
            c => quoted.push(c),
        }
    }
    quoted.push('\'');
    quoted
}

/// A bash process that would run a script, ready to start.
struct Prepared {
    process: Process,
    /// The bash it is.
    bash: PathBuf,
    /// The file the script was written to, when it was too long to be an
    /// argument. Removed when this is dropped, so it has to outlive the
    /// process.
    temp: Option<Temp>,
}

/// The bash process that would run `script`.
fn command(script: Script, env: &[(&str, String)], dir: Option<&Path>) -> Result<Prepared, String> {
    let bash = bash();
    let mut process = Process::new(&bash);
    // Under the WSL launcher the variables are written into the script.
    #[cfg(windows)]
    let stated = wsl::stated(&bash, script, env);
    #[cfg(windows)]
    let script = match (&stated, script) {
        (Some(text), Script::Text(_)) => Script::Text(text),
        (Some(text), Script::Named(_, name, args)) => Script::Named(text, name, args),
        _ => script,
    };
    let temp = pass_script(&mut process, &bash, script)
        .map_err(|error| format!("the script is too long to hand to bash, and could not be written to a file for it: {error}"))?;
    if let Some(dir) = dir {
        process.current_dir(dir);
    }
    set_env(&mut process, env);
    #[cfg(windows)]
    wsl::forward(&mut process, env);

    // Anything yio has printed so far must reach the terminal before the
    // script's own output does.
    let _ = std::io::stdout().flush();
    Ok(Prepared { process, bash, temp })
}

/// Adds `env` to the environment the process inherits.
#[cfg(not(windows))]
fn set_env(process: &mut Process, env: &[(&str, String)]) {
    process.envs(env.iter().map(|(name, value)| (*name, value.as_str())));
}

/// Adds `env` to the environment the process inherits, under the names
/// exactly as they are written.
///
/// Windows compares the names of environment variables without regard to
/// case, and the standard library, asked to set `target` where `TARGET` is
/// inherited, keeps the inherited spelling. Bash does tell the two apart,
/// so the script would find `$target` empty. The environment is therefore
/// put together here: what is inherited, without the variables that `env`
/// replaces, then `env`.
#[cfg(windows)]
fn set_env(process: &mut Process, env: &[(&str, String)]) {
    process.env_clear();
    for (name, value) in inherited(std::env::vars_os(), env) {
        process.env(name, value);
    }
    process.envs(env.iter().map(|(name, value)| (*name, value.as_str())));
}

/// The variables of `all` that `env` does not replace: those whose name is
/// not one of its names, whatever the case.
#[cfg(any(windows, test))]
fn inherited<T: AsRef<std::ffi::OsStr>>(
    all: impl Iterator<Item = (T, T)>,
    env: &[(&str, String)],
) -> impl Iterator<Item = (T, T)> {
    all.filter(move |(name, _)| {
        let name = name.as_ref().to_str();
        !name.is_some_and(|name| env.iter().any(|(own, _)| own.eq_ignore_ascii_case(name)))
    })
}

/// The error for a bash that did not start.
///
/// The usual reason is that there is none, which the system reports as a
/// file not being found without saying which. It says the same when the
/// directory to run in is missing, so that is ruled out first.
fn not_started(bash: &Path, dir: Option<&Path>, error: std::io::Error) -> String {
    explain(bash, chosen().is_some(), dir, error)
}

/// The same, told whether `bash` is one that `YIO_BASH` named. That one is
/// the only bash tried, so the error is about it and not about `PATH`.
fn explain(bash: &Path, named: bool, dir: Option<&Path>, error: std::io::Error) -> String {
    // What Windows answers when a command line is longer than it allows.
    if cfg!(windows) && error.raw_os_error() == Some(206) {
        return format!(
            "could not run `{}`: its arguments are longer than the 32,767 characters Windows allows on a command line",
            bash.display()
        );
    }
    let nowhere = dir.is_some_and(|dir| !dir.is_dir());
    if named {
        return format!("could not run `{}`, which {BASH_VAR} names: {error}", bash.display());
    }
    if error.kind() != std::io::ErrorKind::NotFound || nowhere {
        return format!("could not run `{}`: {error}", bash.display());
    }
    let hint = if cfg!(windows) { "; Git for Windows and WSL each come with one" } else { "" };
    format!("there is no `bash` on PATH, and yio runs every script with it{hint}")
}

/// Runs one script and gives its exit code, which is zero on success.
pub fn run_one(script: Script, env: &[(&str, String)], dir: Option<&Path>) -> Result<u8, String> {
    wait(command(script, env, dir)?, dir)
}

/// Starts a prepared bash, waits for it, and gives its exit code.
fn wait(prepared: Prepared, dir: Option<&Path>) -> Result<u8, String> {
    let Prepared { mut process, bash, temp } = prepared;
    // Ctrl-C goes to everything the terminal is running, this process
    // included. The script decides what it means: it may be cleaning up,
    // or be a program that takes Ctrl-C as input. So from here until the
    // script is done, an interrupt does not end `yio`. It starts before
    // the script does: started after, an interrupt in between would end
    // `yio` and leave a script that has trapped it running alone.
    let waiting = interrupt::Ignored::start();
    let mut child = process.spawn().map_err(|error| not_started(&bash, dir, error))?;
    let status = child.wait();
    drop(waiting);
    // Bash has read all it will of a script that was written to a file.
    drop(temp);
    let status = status.map_err(|error| format!("could not wait for `{}`: {error}", bash.display()))?;
    if status.success() {
        return Ok(0);
    }
    // A script that a signal ended is reported the way a shell reports it,
    // as 128 plus the signal: 130 for the interrupt of Ctrl-C.
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return Ok(u8::try_from(signal.saturating_add(128)).unwrap_or(1));
    }
    // Windows has no signals. A program that Ctrl-C ended exits with this.
    const CONTROL_C_EXIT: i32 = 0xC000_013A_u32 as i32;
    if cfg!(windows) && status.code() == Some(CONTROL_C_EXIT) {
        return Ok(130);
    }
    let code = status.code().and_then(|code| u8::try_from(code).ok());
    Ok(code.filter(|code| *code != 0).unwrap_or(1))
}

/// Runs the script that nothing comes after, by letting it take over this
/// process. It only comes back when bash could not be started.
///
/// With `yio` out of the way, the script is the program the calling shell
/// is waiting for. Its exit code, or the signal that ended it, reaches that
/// shell untranslated. There is one process fewer besides.
///
/// A script that had to be written to a file is waited for instead, since
/// someone has to remove the file.
///
/// Not in the unit tests, where the process is the test run.
#[cfg(all(unix, not(test)))]
fn run_last(script: Script, env: &[(&str, String)], dir: Option<&Path>) -> Result<u8, String> {
    use std::os::unix::process::CommandExt;
    let mut prepared = command(script, env, dir)?;
    if prepared.temp.is_some() {
        return wait(prepared, dir);
    }
    Err(not_started(&prepared.bash, dir, prepared.process.exec()))
}

/// Where a process cannot be replaced, the last script runs like the rest.
#[cfg(not(all(unix, not(test))))]
fn run_last(script: Script, env: &[(&str, String)], dir: Option<&Path>) -> Result<u8, String> {
    run_one(script, env, dir)
}

/// A script as bash is given it: its text, when it is given as text, and
/// the words that follow.
fn parts<'a>(script: Script<'a>) -> (Option<&'a str>, Vec<&'a str>) {
    let words = |first: &'a str, args: &'a [String]| {
        std::iter::once(first).chain(args.iter().map(String::as_str)).collect()
    };
    match script {
        Script::Text(text) => (Some(text), Vec::new()),
        Script::File(file, args) => (None, words(file, args)),
        Script::Named(text, name, args) => (Some(text), words(name, args)),
    }
}

/// The longest script handed to bash as an argument, in bytes. Linux takes
/// no single argument of 128 KiB or more, however much room there is for
/// all of them together.
#[cfg(not(windows))]
const LONGEST_INLINE: usize = 100_000;

/// Adds the arguments that make `bash` run `script`.
///
/// A script is given as the argument of `-c`. One too long for that is
/// written to a file, which bash is given to run in its place; the file is
/// handed back, to be kept until bash is done. The script cannot tell the
/// difference except by `$0`, which is then that file.
#[cfg(not(windows))]
fn pass_script(process: &mut Process, _bash: &Path, script: Script) -> std::io::Result<Option<Temp>> {
    match parts(script) {
        (Some(text), rest) if text.len() <= LONGEST_INLINE => {
            process.arg("-c").arg(text).args(rest);
            Ok(None)
        }
        (Some(text), rest) => {
            let temp = Temp::write(text)?;
            // The first word names the script, which the file now does.
            process.arg(&temp.0).args(rest.iter().skip(1));
            Ok(Some(temp))
        }
        (None, rest) => {
            process.args(rest);
            Ok(None)
        }
    }
}

/// The longest command line bash is started with, in UTF-16 units. Windows
/// allows 32,767, the end marker and the program's own name included.
#[cfg(windows)]
const LONGEST_LINE: usize = 32_000;

/// Adds the arguments that make `bash` run `script`.
///
/// A script is given as the argument of `-c`. When that would make the
/// command line longer than Windows allows, the script is written to a
/// file, which bash is given to run in its place; the file is handed back,
/// to be kept until bash is done. The script cannot tell the difference
/// except by `$0`, which is then that file.
///
/// Every word is quoted here, in the way the bash at hand needs. See `wsl`.
#[cfg(windows)]
fn pass_script(process: &mut Process, bash: &Path, script: Script) -> std::io::Result<Option<Temp>> {
    use std::os::windows::process::CommandExt;

    let launcher = wsl::is_launcher(bash);
    let word = |text: &str| if launcher { quote(text) } else { wsl::always_quoted(text) };
    let units = |text: &str| text.encode_utf16().count();

    let (text, rest) = parts(script);
    let rest: Vec<String> = rest.into_iter().map(word).collect();
    let Some(text) = text else {
        process.raw_arg(rest.join(" "));
        return Ok(None);
    };
    let inline = word(text);
    // The program's name, in quotes, then ` -c `, then each word and the
    // space before it.
    let line = units(&bash.to_string_lossy()) + 6 + units(&inline) + rest.iter().map(|word| units(word) + 1).sum::<usize>();
    if line <= LONGEST_LINE {
        process.arg("-c").raw_arg(inline);
        if !rest.is_empty() {
            process.raw_arg(rest.join(" "));
        }
        return Ok(None);
    }
    let temp = Temp::write(text)?;
    let path = temp.0.to_string_lossy();
    process.raw_arg(if launcher { wsl::translated(&path) } else { wsl::always_quoted(&path.replace('\\', "/")) });
    // The first word names the script, which the file now does.
    if rest.len() > 1 {
        process.raw_arg(rest[1..].join(" "));
    }
    Ok(Some(temp))
}

/// A script written to a file of its own, which is removed when this is
/// dropped.
struct Temp(PathBuf);

impl Temp {
    fn write(text: &str) -> std::io::Result<Temp> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNT: AtomicUsize = AtomicUsize::new(0);

        let dir = std::env::temp_dir();
        loop {
            let count = COUNT.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!("yio-{}-{count}.bash", std::process::id()));
            let mut options = std::fs::OpenOptions::new();
            // Never a file that is already there, which in a directory
            // everyone can write to might be someone else's.
            options.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            match options.open(&path) {
                Ok(mut file) => {
                    let temp = Temp(path);
                    file.write_all(text.as_bytes())?;
                    return Ok(temp);
                }
                // Left by an earlier process with this one's number.
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && count < 1000 => {}
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The bash that `YIO_BASH` names, if it names one.
fn chosen() -> Option<PathBuf> {
    std::env::var_os(BASH_VAR).filter(|bash| !bash.is_empty()).map(PathBuf::from)
}

/// The bash to run: the one `YIO_BASH` names, and otherwise the first one
/// on `PATH`.
///
/// On Windows that lookup is done here rather than left to the standard
/// library, which searches the system directories before `PATH` and so picks
/// the WSL launcher in System32 even when another bash comes first.
fn bash() -> PathBuf {
    if let Some(chosen) = chosen() {
        return chosen;
    }
    #[cfg(windows)]
    {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let found = std::env::split_paths(&path)
            .map(|dir| dir.join("bash.exe"))
            .find(|candidate| candidate.is_file());
        if let Some(found) = found {
            return found;
        }
    }
    PathBuf::from("bash")
}

/// Keeps Ctrl-C from ending `yio` while a script it started is running.
mod interrupt {
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// How many scripts are being waited for. Only the first one changes
    /// anything, and only the last one puts it back.
    static WAITING: AtomicUsize = AtomicUsize::new(0);

    /// While one of these exists, an interrupt from the terminal does not
    /// end this process. A program started meanwhile is not affected: an
    /// interrupt means to it what it would have meant without this.
    pub struct Ignored(());

    impl Ignored {
        pub fn start() -> Ignored {
            if WAITING.fetch_add(1, Ordering::SeqCst) == 0 {
                sys::ignore();
            }
            Ignored(())
        }
    }

    impl Drop for Ignored {
        fn drop(&mut self) {
            if WAITING.fetch_sub(1, Ordering::SeqCst) == 1 {
                sys::restore();
            }
        }
    }

    /// The standard library cannot change what a signal does. This one
    /// function of the system is all that takes.
    #[cfg(unix)]
    mod sys {
        use std::sync::atomic::{AtomicUsize, Ordering};

        /// Ctrl-C and Ctrl-\, which the terminal sends to every process
        /// in the foreground.
        const SIGNALS: [i32; 2] = [2, 3];
        const IGNORE: usize = 1;
        /// What `signal` answers when it fails.
        const FAILED: usize = usize::MAX;

        /// What each signal did before, to put back.
        static BEFORE: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

        unsafe extern "C" {
            /// A handler is a function or one of two small numbers, and
            /// either fits in a `usize`.
            fn signal(signal: i32, handler: usize) -> usize;
        }

        /// Does nothing, which is all it takes: a signal that has a handler
        /// does not end the process. The signal is not set to be ignored
        /// instead, because a program started meanwhile would inherit
        /// that, and bash cannot trap a signal it was started ignoring. A
        /// handler is never inherited.
        extern "C" fn stay(_signal: i32) {}

        pub fn ignore() {
            let stay = stay as extern "C" fn(i32) as usize;
            for (signal_no, before) in SIGNALS.iter().zip(&BEFORE) {
                // SAFETY: `signal` is in the C library every Unix program
                // is linked with, and `stay` touches nothing, so it can
                // run at any moment.
                let was = unsafe { signal(*signal_no, stay) };
                if was == IGNORE {
                    // `yio` itself was started with the signal ignored,
                    // as under `nohup`. That is for the script to inherit.
                    // SAFETY: as above, and ignoring runs no code.
                    unsafe { signal(*signal_no, IGNORE) };
                }
                before.store(was, Ordering::SeqCst);
            }
        }

        pub fn restore() {
            for (signal_no, before) in SIGNALS.iter().zip(&BEFORE) {
                let before = before.load(Ordering::SeqCst);
                if before != FAILED {
                    // SAFETY: as above. The handler is the one that was
                    // in place before, which `signal` itself gave.
                    unsafe { signal(*signal_no, before) };
                }
            }
        }
    }

    /// The same for the Windows console, which tells every program
    /// attached to it about Ctrl-C and ends those that do not answer.
    #[cfg(windows)]
    mod sys {
        type Handler = unsafe extern "system" fn(event: u32) -> i32;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetConsoleCtrlHandler(handler: Option<Handler>, add: i32) -> i32;
        }

        /// Answers Ctrl-C (0) and Ctrl-Break (1) with "dealt with", and
        /// leaves the rest, such as the console closing, to end the
        /// process as they would.
        unsafe extern "system" fn stay(event: u32) -> i32 {
            i32::from(event <= 1)
        }

        pub fn ignore() {
            // SAFETY: `stay` is a function of this program that touches
            // nothing, so it can be called on any thread at any time. A
            // handler given this way is not passed on to child processes.
            unsafe { SetConsoleCtrlHandler(Some(stay), 1) };
        }

        pub fn restore() {
            // SAFETY: takes away the handler added above.
            unsafe { SetConsoleCtrlHandler(Some(stay), 0) };
        }
    }

    #[cfg(not(any(unix, windows)))]
    mod sys {
        pub fn ignore() {}
        pub fn restore() {}
    }
}

/// Workarounds for `C:\Windows\System32\bash.exe`, which is not a bash but a
/// launcher that starts one inside WSL.
#[cfg(windows)]
mod wsl {
    use std::path::Path;
    use std::process::Command as Process;

    use super::{Script, exports, quote};

    /// The launcher is the only `bash.exe` that lives in the system
    /// directory.
    ///
    /// It does not hand its arguments to bash as they are. It passes the
    /// rest of its command line through a shell inside WSL, so a script
    /// given the usual way is expanded once there and again by the bash
    /// that runs it: `'$HOME'` arrives already expanded and `awk`'s `$1`
    /// is gone. Writing each argument as one single-quoted shell word, as
    /// `quote` does, makes that first pass leave it alone.
    pub fn is_launcher(bash: &Path) -> bool {
        let Some(root) = std::env::var_os("SystemRoot") else {
            return false;
        };
        let system = Path::new(&root).join("System32");
        bash.parent()
            .is_some_and(|dir| dir.as_os_str().eq_ignore_ascii_case(system.as_os_str()))
    }

    /// A Windows path as a word for the launcher's command line that names
    /// the same file inside WSL, where `C:\Temp` is `/mnt/c/Temp` unless
    /// the drives are mounted elsewhere. The shell that the command line
    /// passes through is what works out which, with WSL's own `wslpath`.
    pub fn translated(path: &str) -> String {
        format!("\"$(wslpath -u {})\"", quote(path))
    }

    /// The text of `script` with the variables of `env` set at its start,
    /// when `bash` is the launcher and the script is given as text.
    ///
    /// WSL sets some variables itself for every program it starts: `NAME`
    /// to the computer's name, and `USER`, `LOGNAME`, `HOME`, `SHELL`, and
    /// `WSL_DISTRO_NAME`. Its value wins over one forwarded with `WSLENV`,
    /// so a script with `(NAME)` in its heading was given the computer's
    /// name instead of the argument. Which names those are is for WSL to
    /// say, and may change. So every variable is set in the script itself,
    /// as a list is, which nothing comes after.
    ///
    /// The statement goes on the script's first line, so that the line
    /// numbers in bash's error messages still match the code block.
    ///
    /// A script that is a file to run, which is a plugin, is left as it
    /// is. Its variables are forwarded, and are all `YIO_` ones.
    pub fn stated(bash: &Path, script: Script, env: &[(&str, String)]) -> Option<String> {
        if !is_launcher(bash) {
            return None;
        }
        let text = match script {
            Script::Text(text) | Script::Named(text, ..) => text,
            Script::File(..) => return None,
        };
        Some(format!("{}; {text}", exports(env)?))
    }

    /// The launcher only forwards the variables named in `WSLENV`. The loader
    /// reserves that name, so this never replaces a value from a `yio.md`.
    pub fn forward(process: &mut Process, env: &[(&str, String)]) {
        let mut names = std::env::var("WSLENV").unwrap_or_default();
        for (name, _) in env {
            if !names.is_empty() {
                names.push(':');
            }
            names.push_str(name);
        }
        process.env("WSLENV", names);
    }

    /// `arg` in double quotes, as it goes onto a Windows command line.
    ///
    /// This is for every other bash on Windows, such as Git Bash. Those are
    /// built on MSYS or Cygwin, which read the command line again when the
    /// program that started them is a Windows one: an argument that is not
    /// quoted has `*` expanded against the files in the directory, `'`
    /// taken as the start of a quotation, `@name` replaced with the
    /// contents of a file, and a line break taken as the end of the
    /// argument. The standard library quotes an argument only when it has
    /// a space or a tab in it. So a script, and the arguments a plugin is
    /// told, which can be anything, are always quoted here.
    pub fn always_quoted(arg: &str) -> String {
        let mut quoted = String::from('"');
        let mut backslashes = 0;
        for c in arg.chars() {
            match c {
                '\\' => backslashes += 1,
                // A quote needs a backslash, and each backslash before it
                // one more, or they would be read as escaping the quote.
                '"' => {
                    quoted.extend(std::iter::repeat_n('\\', backslashes + 1));
                    backslashes = 0;
                }
                _ => backslashes = 0,
            }
            quoted.push(c);
        }
        // The same goes for backslashes before the closing quote.
        quoted.extend(std::iter::repeat_n('\\', backslashes));
        quoted.push('"');
        quoted
    }

    #[cfg(test)]
    mod tests {
        use std::path::Path;

        use super::super::Script;
        use super::{always_quoted, stated};

        #[test]
        fn the_launcher_is_given_the_variables_in_the_script() {
            let root = std::env::var("SystemRoot").unwrap();
            let launcher = Path::new(&root).join("System32").join("bash.exe");
            let env = [("NAME", "it's".to_string()), ("YIO_HELP", "false".to_string())];
            let args = ["go".to_string()];

            let text = stated(&launcher, Script::Text("echo \"$NAME\"\nexit 3"), &env);
            // On the first line, so the second is still the second.
            assert_eq!(text.as_deref(), Some("export NAME='it'\\''s' YIO_HELP='false'; echo \"$NAME\"\nexit 3"));
            let text = stated(&launcher, Script::Named("echo hi", "1_p.bash", &args), &env);
            assert_eq!(text.as_deref(), Some("export NAME='it'\\''s' YIO_HELP='false'; echo hi"));

            // A file is run as it is, a script with no variables has
            // nothing to add, and no other bash needs any of this.
            assert_eq!(stated(&launcher, Script::File("1_p.bash", &args), &env), None);
            assert_eq!(stated(&launcher, Script::Text("echo hi"), &[]), None);
            assert_eq!(stated(Path::new(r"C:\Program Files\Git\bin\bash.exe"), Script::Text("echo hi"), &env), None);
        }

        #[test]
        fn quotes_an_argument_for_a_windows_command_line() {
            assert_eq!(always_quoted("plain"), r#""plain""#);
            assert_eq!(always_quoted(""), r#""""#);
            assert_eq!(always_quoted("it's *"), r#""it's *""#);
            assert_eq!(always_quoted(r#"a"b"#), r#""a\"b""#);
            assert_eq!(always_quoted(r"dir\file"), r#""dir\file""#);
            assert_eq!(always_quoted(r#"a\"b"#), r#""a\\\"b""#);
            assert_eq!(always_quoted(r"ends\"), r#""ends\\""#);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process::ExitCode;

    use super::{Script, Temp, array, explain, exports, inherited, is_idle, parts, plan, quote, run};

    #[test]
    fn a_variable_replaces_an_inherited_one_of_the_same_name_in_any_case() {
        let all = [("Path", "C:\\bin"), ("TARGET", "old"), ("Home", "C:\\Users\\me"), ("OTHER", "kept")];
        let env = [("target", "new".to_string()), ("PATH", "bin".to_string())];
        // What is left is what the script's own variables are added to, so
        // each of those arrives under the name it was written with.
        let left: Vec<_> = inherited(all.into_iter(), &env).collect();
        assert_eq!(left, [("Home", "C:\\Users\\me"), ("OTHER", "kept")]);
    }

    #[test]
    fn variables_are_set_by_one_statement() {
        assert_eq!(exports(&[]), None);
        let env = [("NAME", "it's $HOME".to_string()), ("EMPTY", String::new())];
        assert_eq!(exports(&env).as_deref(), Some("export NAME='it'\\''s $HOME' EMPTY=''"));
    }

    #[test]
    fn a_script_is_text_or_a_file_and_then_its_words() {
        let args = ["one".to_string(), "two words".to_string()];
        assert_eq!(parts(Script::Text("echo hi")), (Some("echo hi"), vec![]));
        assert_eq!(parts(Script::File("x.bash", &args)), (None, vec!["x.bash", "one", "two words"]));
        // Text that stands for a file is still given the file's name.
        let named = Script::Named("echo hi", "x.bash", &args);
        assert_eq!(parts(named), (Some("echo hi"), vec!["x.bash", "one", "two words"]));
    }

    #[test]
    fn a_script_written_to_a_file_is_removed_afterwards() {
        let first = Temp::write("echo one\n").unwrap();
        let second = Temp::write("echo two\n").unwrap();
        assert_ne!(first.0, second.0);
        assert_eq!(std::fs::read_to_string(&first.0).unwrap(), "echo one\n");
        let path = first.0.clone();
        drop(first);
        assert!(!path.exists());
        assert!(second.0.exists());
    }

    #[test]
    fn a_missing_bash_is_said_in_so_many_words() {
        use std::io::{Error, ErrorKind};
        use std::path::Path;

        let bash = Path::new("bash");
        let missing = explain(bash, false, None, Error::from(ErrorKind::NotFound));
        assert!(missing.starts_with("there is no `bash` on PATH, and yio runs every script with it"), "{missing}");
        // Where to get one is only a question on Windows.
        assert_eq!(missing.contains("Git for Windows"), cfg!(windows));

        // Anything else is reported as the system put it.
        let denied = explain(bash, false, None, Error::from(ErrorKind::PermissionDenied));
        assert!(denied.starts_with("could not run `bash`: "), "{denied}");
        // So is a directory that is not there, which looks the same to the
        // system as a bash that is not.
        let nowhere = explain(bash, false, Some(Path::new("no/such/directory")), Error::from(ErrorKind::NotFound));
        assert!(nowhere.starts_with("could not run `bash`: "), "{nowhere}");

        // A bash that was asked for by name is not looked for on PATH, so
        // PATH is not what the error is about.
        let named = explain(Path::new("my/bash"), true, None, Error::from(ErrorKind::NotFound));
        assert!(named.starts_with("could not run `my/bash`, which YIO_BASH names: "), "{named}");
    }

    #[test]
    fn a_script_of_only_comments_gives_bash_nothing_to_do() {
        for idle in ["", "\n\n", "# Answered by a plugin.", "  # one\n\t# two\n\n#!/bin/sh"] {
            assert!(is_idle(idle), "{idle:?}");
        }
        for busy in ["true", "# note\necho hi", "echo hi # note", ": # no-op", "\u{a0}# not a blank to bash"] {
            assert!(!is_idle(busy), "{busy:?}");
        }
        // Nothing is started for one, so this passes where there is no bash.
        let idle = ["# Answered by a plugin.\n".to_string()];
        assert_eq!(run(&idle, &[], None, None), Ok(ExitCode::SUCCESS));
    }

    #[test]
    fn a_plan_shows_the_values_and_each_script() {
        let scripts = ["set -e\necho \"$TARGET\"\n".to_string(), "# Answered by a plugin.\n".to_string()];
        let vars = [("TARGET", "it's web".to_string()), ("RELEASE", "false".to_string())];
        let names = ["a".to_string(), "b c".to_string()];
        assert_eq!(
            plan("yio build", "docs/yio.md", &scripts, &[12, 20], &vars, Some(("NAMES", &names))),
            "\
# Dry run of `yio build`: nothing below has been run.
TARGET='it'\\''s web'
RELEASE='false'
NAMES=('a' 'b c')

# docs/yio.md, line 12
set -e
echo \"$TARGET\"

# docs/yio.md, line 20: only comments, so bash is not started
# Answered by a plugin.
"
        );
        // A command that takes nothing has no values to show.
        assert_eq!(
            plan("yio lint", "yio.md", &["true\n".to_string()], &[5], &[], None),
            "# Dry run of `yio lint`: nothing below has been run.\n\n# yio.md, line 5\ntrue\n"
        );
    }

    #[test]
    fn quotes_text_as_one_shell_word() {
        assert_eq!(quote("echo \"$HOME\"\n"), "'echo \"$HOME\"\n'");
        assert_eq!(quote("echo 'a b'"), "'echo '\\''a b'\\'''");
    }

    #[test]
    fn writes_a_list_as_a_bash_array() {
        let list = |values: &[&str]| {
            let values: Vec<String> = values.iter().map(|value| value.to_string()).collect();
            array("TERMS", &values)
        };
        assert_eq!(list(&[]), "TERMS=()");
        assert_eq!(list(&["built-in", "functions"]), "TERMS=('built-in' 'functions')");
        // Nothing in a value is left for bash to expand or split.
        assert_eq!(
            list(&["two words", "$HOME", "it's", "", "*"]),
            "TERMS=('two words' '$HOME' 'it'\\''s' '' '*')"
        );
    }
}
