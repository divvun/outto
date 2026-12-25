use std::path::Path;
use std::process::{Command, Stdio};

use crate::callbacks::{InstallerCallbacks, LogLevel};
use crate::config::paths::parse_log_arg;
use crate::config::{RunEntry, RunPhase, ShowWindow, VariableResolver};
use crate::error::{InstallerError, InstallerResult};
use crate::manifest::{CoreAction, InstallManifest, UninstallHook};

pub fn execute_phase_commands<A>(
    entries: &[RunEntry],
    phase: &RunPhase,
    resolver: &VariableResolver,
    manifest: &mut InstallManifest<A>,
    callbacks: &dyn InstallerCallbacks,
) -> InstallerResult<()>
where
    A: From<CoreAction>,
{
    for entry in entries.iter().filter(|e| &e.phase == phase) {
        execute_command(entry, resolver, manifest, callbacks)?;
    }
    Ok(())
}

fn phase_name(phase: &RunPhase) -> &'static str {
    match phase {
        RunPhase::BeforeInstall => "before_install",
        RunPhase::AfterInstall => "after_install",
        RunPhase::BeforeUninstall => "before_uninstall",
        RunPhase::AfterUninstall => "after_uninstall",
    }
}

/// Resolve a `[[run]]` entry into a ready-to-run command.
///
/// The program and working directory are paths, so they go through
/// `resolve_path`, which on Windows turns `/` into `\`. That matters beyond
/// tidiness: `#{sys}/cmd.exe` resolved to `C:\Windows\System32/cmd.exe`, and
/// cmd.exe started under that name fails every command with "The system
/// cannot find the path specified".
pub fn resolve_command(
    entry: &RunEntry,
    resolver: &VariableResolver,
) -> InstallerResult<UninstallHook> {
    let command = resolver
        .resolve_path(&entry.command)?
        .to_string_lossy()
        .into_owned();
    let arguments = entry
        .arguments
        .as_deref()
        .map(|a| resolver.resolve_arguments(a))
        .transpose()?
        .map(|a| split_args(&a))
        .unwrap_or_default();
    check_log_args(&arguments)?;
    let working_dir = entry
        .working_dir
        .as_deref()
        .map(|wd| resolver.resolve_path(wd))
        .transpose()?
        .map(|wd| wd.to_string_lossy().into_owned());
    Ok(UninstallHook {
        phase: entry.phase.clone(),
        command,
        arguments,
        working_dir,
        wait: entry.wait,
        show: entry.show.clone(),
        run_as_original_user: entry.run_as_original_user,
        required: entry.required,
    })
}

/// A `required` command has to be waited for, since its exit code decides the
/// outcome, and can't run after uninstall: the package is gone by then, so its
/// failure could neither stop nor undo anything.
pub fn validate_required(phase: &RunPhase, wait: bool, required: bool) -> Result<(), String> {
    if !required {
        Ok(())
    } else if !wait {
        Err("a required command needs wait = true".into())
    } else if *phase == RunPhase::AfterUninstall {
        Err("after_uninstall commands can't be required".into())
    } else {
        Ok(())
    }
}

/// `#{log_arg:NAME}` stands for a whole argument or for nothing, so it can't
/// be part of a longer one.
fn check_log_args(arguments: &[String]) -> InstallerResult<()> {
    match arguments
        .iter()
        .find(|a| a.contains("#{log_arg:") && parse_log_arg(a).is_none())
    {
        Some(arg) => Err(InstallerError::Config(format!(
            "`{arg}`: #{{log_arg:NAME}} has to be an argument of its own"
        ))),
        None => Ok(()),
    }
}

/// Where a `[[run]]` entry uses `#{log_arg:NAME}`, check when the config is
/// read what [`resolve_command`] would refuse at install time: anywhere but
/// in the arguments, or as part of a longer argument.
pub fn validate_log_args(
    command: &str,
    arguments: Option<&str>,
    working_dir: Option<&str>,
) -> Result<(), String> {
    if command.contains("#{log_arg:") || working_dir.is_some_and(|wd| wd.contains("#{log_arg:")) {
        return Err("#{log_arg:NAME} can only be used in the arguments".into());
    }
    check_log_args(&split_args(arguments.unwrap_or_default())).map_err(|e| match e {
        InstallerError::Config(message) => message,
        e => e.to_string(),
    })
}

/// `cmd` as it runs now, each `#{log_arg:NAME}` argument replaced by
/// `/LOG=<the child log next to log>`, or dropped when nothing is logged.
fn with_log_args(cmd: &UninstallHook, log: Option<&Path>) -> UninstallHook {
    let arguments = cmd
        .arguments
        .iter()
        .filter_map(|arg| match parse_log_arg(arg) {
            Some(name) => log.map(|log| {
                format!(
                    "/LOG={}",
                    crate::logfile::child_log_path(log, name).display()
                )
            }),
            None => Some(arg.clone()),
        })
        .collect();
    UninstallHook {
        arguments,
        ..cmd.clone()
    }
}

/// The `before_uninstall` and `after_uninstall` entries of `entries`, in
/// config order, resolved for recording in the manifest.
pub fn resolve_uninstall_hooks(
    entries: &[RunEntry],
    resolver: &VariableResolver,
) -> InstallerResult<Vec<UninstallHook>> {
    entries
        .iter()
        .filter(|e| {
            matches!(
                e.phase,
                RunPhase::BeforeUninstall | RunPhase::AfterUninstall
            )
        })
        .map(|e| resolve_command(e, resolver))
        .collect()
}

/// Run the recorded uninstall hooks of `phase`, in order. A hook that can't be
/// started or exits non-zero is logged and the uninstall carries on, unless it
/// is `required`, when the uninstall stops there with the error. `None` means
/// the manifest predates recorded hooks.
pub fn run_uninstall_hooks(
    hooks: Option<&[UninstallHook]>,
    phase: &RunPhase,
    callbacks: &dyn InstallerCallbacks,
) -> InstallerResult<()> {
    let phase_str = phase_name(phase);
    let Some(hooks) = hooks else {
        callbacks.on_log(
            LogLevel::Warn,
            &format!(
                "Run: this install's manifest does not record its uninstall commands; \
                 any {phase_str} commands it had cannot be run"
            ),
        );
        return Ok(());
    };
    for hook in hooks.iter().filter(|h| &h.phase == phase) {
        let hook = &with_log_args(hook, crate::logfile::path());
        log_executing(phase_str, hook, callbacks);
        match run_program(hook, callbacks) {
            Ok(Ran::Exited { code, stderr }) => {
                check_exit(hook, code, &stderr, callbacks)?;
            }
            Ok(Ran::Spawned) => log_spawned(hook, callbacks),
            Ok(Ran::Unavailable(_)) => unreachable!("run_program falls back itself"),
            Err(e) if hook.required => return Err(e),
            Err(e) => callbacks.on_log(LogLevel::Warn, &format!("Run: {e}")),
        }
    }
    Ok(())
}

fn log_executing(phase_str: &str, cmd: &UninstallHook, callbacks: &dyn InstallerCallbacks) {
    callbacks.on_log(
        LogLevel::Info,
        &format!(
            "Run: executing ({phase_str}): {} {}",
            cmd.command,
            cmd.arguments.join(" ")
        ),
    );
}

fn log_spawned(cmd: &UninstallHook, callbacks: &dyn InstallerCallbacks) {
    let who = if cmd.run_as_original_user {
        " as the signed-in user"
    } else {
        ""
    };
    callbacks.on_log(
        LogLevel::Info,
        &format!("Run: started {}{who} (not waiting)", cmd.command),
    );
}

enum Ran {
    Exited { code: i32, stderr: String },
    Spawned,
    Unavailable(&'static str),
}

/// Start `cmd`, waiting for it if asked to. With `run_as_original_user` on
/// Windows it runs with the desktop user's token when possible, otherwise as
/// the current user.
fn run_program(cmd: &UninstallHook, callbacks: &dyn InstallerCallbacks) -> InstallerResult<Ran> {
    if !cmd.run_as_original_user {
        return run_as_current_user(cmd);
    }
    match run_as_original_user(cmd)? {
        Ran::Unavailable(reason) => {
            callbacks.on_log(
                LogLevel::Info,
                &format!("Run: {reason}; running as the current user"),
            );
            run_as_current_user(cmd)
        }
        ran => Ok(ran),
    }
}

#[cfg(windows)]
fn run_as_original_user(cmd: &UninstallHook) -> InstallerResult<Ran> {
    use super::original_user::{self, Outcome};
    let program =
        crate::system_program::resolve(&cmd.command).map_err(|e| InstallerError::CommandExec {
            command: cmd.command.clone(),
            message: e.to_string(),
        })?;
    Ok(
        match original_user::run(
            &program.to_string_lossy(),
            &cmd.arguments,
            cmd.working_dir.as_deref(),
            &cmd.show,
            cmd.wait,
        )? {
            Outcome::Unavailable(reason) => Ran::Unavailable(reason),
            Outcome::Spawned => Ran::Spawned,
            Outcome::Exited(code) => Ran::Exited {
                code: code as i32,
                stderr: String::new(),
            },
        },
    )
}

#[cfg(not(windows))]
fn run_as_original_user(_cmd: &UninstallHook) -> InstallerResult<Ran> {
    Ok(Ran::Unavailable(
        "running as the original user is Windows-only",
    ))
}

/// The command that starts `name`, as a manifest gives it. On Windows that is
/// a full path, or a program of Windows' own ([`crate::system_program`]).
#[cfg(windows)]
pub(super) fn program(name: &str) -> std::io::Result<Command> {
    crate::system_program::command(crate::system_program::resolve(name)?)
}

#[cfg(not(windows))]
pub(super) fn program(name: &str) -> std::io::Result<Command> {
    Ok(Command::new(name))
}

fn run_as_current_user(cmd: &UninstallHook) -> InstallerResult<Ran> {
    let mut command = program(&cmd.command).map_err(|e| InstallerError::CommandExec {
        command: cmd.command.clone(),
        message: e.to_string(),
    })?;
    command.args(&cmd.arguments);
    if let Some(ref wd) = cmd.working_dir {
        command.current_dir(wd);
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let creation_flags = match cmd.show {
            ShowWindow::Hidden => 0x08000000,
            _ => 0,
        };
        command.creation_flags(creation_flags);
    }
    #[cfg(not(windows))]
    let _: &ShowWindow = &cmd.show;

    if cmd.wait {
        let output = command.output().map_err(|e| InstallerError::CommandExec {
            command: cmd.command.clone(),
            message: format!("failed to execute: {e}"),
        })?;
        // A process killed by a signal has no code; treat it as a failure.
        Ok(Ran::Exited {
            code: output.status.code().unwrap_or(-1),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    } else {
        // Not this process's own handles: on Windows, those that Task Scheduler
        // gives cannot be passed on.
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| InstallerError::CommandExec {
                command: cmd.command.clone(),
                message: format!("failed to spawn: {e}"),
            })?;
        Ok(Ran::Spawned)
    }
}

fn execute_command<A>(
    entry: &RunEntry,
    resolver: &VariableResolver,
    manifest: &mut InstallManifest<A>,
    callbacks: &dyn InstallerCallbacks,
) -> InstallerResult<()>
where
    A: From<CoreAction>,
{
    let phase_str = phase_name(&entry.phase);
    let cmd = with_log_args(&resolve_command(entry, resolver)?, crate::logfile::path());
    log_executing(phase_str, &cmd, callbacks);

    match run_program(&cmd, callbacks)? {
        Ran::Exited { code, stderr } => {
            if check_exit(&cmd, code, &stderr, callbacks)? {
                manifest.reboot_needed = true;
            }
        }
        Ran::Spawned => log_spawned(&cmd, callbacks),
        Ran::Unavailable(_) => unreachable!("run_program falls back itself"),
    }

    record(manifest, cmd.command, phase_str);
    Ok(())
}

fn record<A>(manifest: &mut InstallManifest<A>, command: String, phase: &str)
where
    A: From<CoreAction>,
{
    manifest.record(CoreAction::CommandExecuted {
        command,
        phase: phase.to_string(),
    });
}

/// Log a command's exit code and return whether it asked for a restart. Any
/// other non-zero code fails a `required` command and is only logged, with
/// its stderr, for the rest.
fn check_exit(
    cmd: &UninstallHook,
    code: i32,
    stderr: &str,
    callbacks: &dyn InstallerCallbacks,
) -> InstallerResult<bool> {
    let command = &cmd.command;
    if is_reboot_exit_code(code) {
        callbacks.on_log(
            LogLevel::Info,
            &format!("Run: {command} exited with {code}, requesting a system restart"),
        );
        Ok(true)
    } else if code == 0 {
        callbacks.on_log(LogLevel::Info, &format!("Run: {command} exited with 0"));
        Ok(false)
    } else if cmd.required {
        Err(InstallerError::CommandExec {
            command: command.clone(),
            message: format!("exited with {code}: {stderr}"),
        })
    } else {
        callbacks.on_log(
            LogLevel::Warn,
            &format!("Run: {command} exited with {code}: {stderr}"),
        );
        Ok(false)
    }
}

/// Windows convention (MSI / many redistributables): 3010 =
/// `ERROR_SUCCESS_REBOOT_REQUIRED`, 1641 = `ERROR_SUCCESS_REBOOT_INITIATED`.
/// Both mean the command succeeded but a restart is needed to finish. (On
/// Unix, exit codes are 0–255, so these never occur there.)
fn is_reboot_exit_code(code: i32) -> bool {
    code == 3010 || code == 1641
}

pub fn split_args(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quote = false;
    let chars = input.chars();

    for ch in chars {
        match ch {
            '"' => in_quote = !in_quote,
            ' ' if !in_quote => {
                if !current.is_empty() {
                    args.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(ch),
        }
    }
    if !current.is_empty() {
        args.push(current);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_split_args() {
        assert_eq!(split_args("--init"), vec!["--init"]);
        assert_eq!(
            split_args("/install /quiet /norestart"),
            vec!["/install", "/quiet", "/norestart"]
        );
        assert_eq!(
            split_args("\"hello world\" test"),
            vec!["hello world", "test"]
        );
        assert_eq!(split_args(""), Vec::<String>::new());
    }

    fn entry(phase: RunPhase, command: &str, arguments: Option<&str>) -> RunEntry {
        RunEntry {
            phase,
            command: command.into(),
            arguments: arguments.map(Into::into),
            wait: true,
            show: ShowWindow::Hidden,
            component: None,
            working_dir: Some("#{app}/bin".into()),
            arch: None,
            run_as_original_user: false,
            required: false,
        }
    }

    fn windows_resolver() -> VariableResolver {
        let mut r = VariableResolver::new()
            .with_windows_paths(true)
            .with_install_dir(std::path::Path::new(r"C:\Program Files\Võro Keyboards"));
        r.set_variable("sys", r"C:\WINDOWS\System32");
        r.set_variable("pf", r"C:\Program Files");
        r
    }

    #[test]
    fn program_path_gets_native_separators() {
        let cmd = resolve_command(
            &entry(RunPhase::AfterInstall, "#{sys}/cmd.exe", Some("/c exit 3")),
            &windows_resolver(),
        )
        .unwrap();
        assert_eq!(cmd.command, r"C:\WINDOWS\System32\cmd.exe");
        // Arguments are not paths: their slashes are switches.
        assert_eq!(cmd.arguments, vec!["/c", "exit", "3"]);
        assert_eq!(
            cmd.working_dir.as_deref(),
            Some(r"C:\Program Files\Võro Keyboards\bin")
        );
    }

    #[test]
    fn uninstall_hooks_are_resolved_in_order() {
        let entries = [
            entry(
                RunPhase::AfterInstall,
                "#{app}/kbdi.exe",
                Some("keyboard_install"),
            ),
            entry(
                RunPhase::BeforeUninstall,
                "#{app}/kbdi.exe",
                Some(r#"keyboard_uninstall "{2cc0c11a-efb4-5241-a262-330a9475c109}""#),
            ),
            entry(
                RunPhase::BeforeUninstall,
                "#{pf}/Divvun/Text Service/unins000.exe",
                Some("/VERYSILENT /SUPPRESSMSGBOXES /NORESTART"),
            ),
            entry(
                RunPhase::AfterUninstall,
                "#{sys}/cmd.exe",
                Some("/c exit 0"),
            ),
        ];
        let hooks = resolve_uninstall_hooks(&entries, &windows_resolver()).unwrap();
        let summary: Vec<(RunPhase, &str, Vec<&str>)> = hooks
            .iter()
            .map(|h| {
                (
                    h.phase.clone(),
                    h.command.as_str(),
                    h.arguments.iter().map(String::as_str).collect(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    RunPhase::BeforeUninstall,
                    r"C:\Program Files\Võro Keyboards\kbdi.exe",
                    vec![
                        "keyboard_uninstall",
                        "{2cc0c11a-efb4-5241-a262-330a9475c109}"
                    ],
                ),
                (
                    RunPhase::BeforeUninstall,
                    r"C:\Program Files\Divvun\Text Service\unins000.exe",
                    vec!["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"],
                ),
                (
                    RunPhase::AfterUninstall,
                    r"C:\WINDOWS\System32\cmd.exe",
                    vec!["/c", "exit", "0"],
                ),
            ]
        );
    }

    #[test]
    fn log_args_are_kept_until_the_command_runs() {
        let entries = [entry(
            RunPhase::BeforeUninstall,
            "#{pf}/Divvun/Text Service/uninstall.exe",
            Some("/VERYSILENT #{log_arg:text-service} /SUPPRESSMSGBOXES"),
        )];
        let hooks = resolve_uninstall_hooks(&entries, &windows_resolver()).unwrap();
        assert_eq!(
            hooks[0].arguments,
            [
                "/VERYSILENT",
                "#{log_arg:text-service}",
                "/SUPPRESSMSGBOXES"
            ]
        );

        let logged = with_log_args(&hooks[0], Some(Path::new("/logs/uninstall.log")));
        assert_eq!(
            logged.arguments,
            [
                "/VERYSILENT".to_string(),
                format!(
                    "/LOG={}",
                    Path::new("/logs")
                        .join("uninstall.text-service.log")
                        .display()
                ),
                "/SUPPRESSMSGBOXES".to_string(),
            ]
        );
        assert_eq!(logged.command, hooks[0].command);

        let unlogged = with_log_args(&hooks[0], None);
        assert_eq!(unlogged.arguments, ["/VERYSILENT", "/SUPPRESSMSGBOXES"]);
    }

    #[test]
    fn log_arg_must_be_an_argument_of_its_own() {
        for arguments in [
            "/LOG=#{log_arg:x}",
            "\"a #{log_arg:x}\"",
            "#{log_arg:x}#{app}",
        ] {
            let entries = [entry(
                RunPhase::AfterInstall,
                "#{sys}/cmd.exe",
                Some(arguments),
            )];
            assert!(
                resolve_command(&entries[0], &windows_resolver()).is_err(),
                "{arguments}"
            );
        }
        let quoted = entry(
            RunPhase::AfterInstall,
            "#{sys}/cmd.exe",
            Some("\"#{log_arg:x}\""),
        );
        assert_eq!(
            resolve_command(&quoted, &windows_resolver())
                .unwrap()
                .arguments,
            ["#{log_arg:x}"]
        );
        let in_command = entry(RunPhase::AfterInstall, "#{log_arg:x}", None);
        assert!(resolve_command(&in_command, &windows_resolver()).is_err());
    }

    #[test]
    fn unknown_variable_in_uninstall_hook_is_an_error() {
        let entries = [entry(RunPhase::BeforeUninstall, "#{nope}/x.exe", None)];
        assert!(resolve_uninstall_hooks(&entries, &windows_resolver()).is_err());
    }

    #[derive(Default)]
    struct Logs(std::sync::Mutex<Vec<(LogLevel, String)>>);

    impl InstallerCallbacks for Logs {
        fn on_progress(&self, _: &str, _: u64, _: u64) {}
        fn on_prompt(&self, _: crate::callbacks::Prompt) -> crate::callbacks::PromptResponse {
            crate::callbacks::PromptResponse::Yes
        }
        fn on_log(&self, level: LogLevel, message: &str) {
            self.0.lock().unwrap().push((level, message.to_string()));
        }
        fn on_error(&self, _: &InstallerError) -> crate::error::ErrorAction {
            crate::error::ErrorAction::Abort
        }
    }

    #[test]
    fn missing_hooks_are_reported_as_unknown() {
        let logs = Logs::default();
        run_uninstall_hooks(None, &RunPhase::BeforeUninstall, &logs).unwrap();
        let logs = logs.0.into_inner().unwrap();
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].0, LogLevel::Warn);
        assert!(logs[0].1.contains("before_uninstall"), "{}", logs[0].1);
    }

    #[cfg(unix)]
    #[test]
    fn uninstall_hooks_run_in_order_and_log_exit_codes() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("out.txt");
        let sh = |phase: RunPhase, script: String| UninstallHook {
            phase,
            command: "/bin/sh".into(),
            arguments: vec!["-c".into(), script],
            working_dir: None,
            wait: true,
            show: ShowWindow::Hidden,
            run_as_original_user: false,
            required: false,
        };
        let hooks = vec![
            sh(
                RunPhase::BeforeUninstall,
                format!("echo one >> '{}'", out.display()),
            ),
            sh(
                RunPhase::AfterUninstall,
                format!("echo after >> '{}'", out.display()),
            ),
            sh(RunPhase::BeforeUninstall, "echo oops >&2; exit 4".into()),
            sh(
                RunPhase::BeforeUninstall,
                format!("echo two >> '{}'", out.display()),
            ),
            UninstallHook {
                command: tmp.path().join("missing").to_string_lossy().into_owned(),
                ..sh(RunPhase::BeforeUninstall, String::new())
            },
        ];
        let logs = Logs::default();
        run_uninstall_hooks(Some(&hooks), &RunPhase::BeforeUninstall, &logs).unwrap();

        assert_eq!(std::fs::read_to_string(&out).unwrap(), "one\ntwo\n");
        let logs = logs.0.into_inner().unwrap();
        let text: Vec<&str> = logs.iter().map(|(_, m)| m.as_str()).collect();
        assert!(
            text.iter().any(|m| m.ends_with("exited with 0")),
            "{text:?}"
        );
        assert!(
            logs.iter()
                .any(|(l, m)| *l == LogLevel::Warn && m.contains("exited with 4: oops")),
            "{text:?}"
        );
        assert!(
            logs.iter()
                .any(|(l, m)| *l == LogLevel::Warn && m.contains("failed to execute")),
            "{text:?}"
        );
        assert!(!text.iter().any(|m| m.contains("after")), "{text:?}");
    }

    #[cfg(unix)]
    fn sh_hook(phase: RunPhase, script: &str, required: bool) -> UninstallHook {
        UninstallHook {
            phase,
            command: "/bin/sh".into(),
            arguments: vec!["-c".into(), script.into()],
            working_dir: None,
            wait: true,
            show: ShowWindow::Hidden,
            run_as_original_user: false,
            required,
        }
    }

    #[cfg(unix)]
    #[test]
    fn required_uninstall_hook_failure_stops_the_hooks() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("out.txt");
        let hooks = vec![
            sh_hook(RunPhase::BeforeUninstall, "echo nope >&2; exit 4", true),
            sh_hook(
                RunPhase::BeforeUninstall,
                &format!("echo later >> '{}'", out.display()),
                false,
            ),
        ];
        let err = run_uninstall_hooks(Some(&hooks), &RunPhase::BeforeUninstall, &Logs::default())
            .unwrap_err();
        assert!(err.to_string().contains("exited with 4: nope"), "{err}");
        assert!(!out.exists());
    }

    #[cfg(unix)]
    #[test]
    fn required_uninstall_hook_that_cannot_start_fails() {
        let hook = UninstallHook {
            command: "/nonexistent/outto-hook".into(),
            ..sh_hook(RunPhase::BeforeUninstall, "", true)
        };
        assert!(
            run_uninstall_hooks(Some(&[hook]), &RunPhase::BeforeUninstall, &Logs::default())
                .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn required_install_command_fails_the_install() {
        let mut manifest = InstallManifest::<CoreAction>::new(
            "no.divvun.test",
            "Test",
            "1.0.0",
            Path::new("/tmp/outto-run-test"),
            vec![],
        );
        let run = |script: &str, required: bool| RunEntry {
            phase: RunPhase::AfterInstall,
            command: "/bin/sh".into(),
            arguments: Some(format!("-c \"{script}\"")),
            working_dir: None,
            required,
            ..entry(RunPhase::AfterInstall, "", None)
        };
        let resolver = VariableResolver::new();
        let logs = Logs::default();

        let optional = [run("exit 4", false)];
        execute_phase_commands(
            &optional,
            &RunPhase::AfterInstall,
            &resolver,
            &mut manifest,
            &logs,
        )
        .unwrap();
        assert_eq!(manifest.actions.len(), 1);

        let required = [run("exit 4", true)];
        let err = execute_phase_commands(
            &required,
            &RunPhase::AfterInstall,
            &resolver,
            &mut manifest,
            &logs,
        )
        .unwrap_err();
        assert!(err.to_string().contains("exited with 4"), "{err}");
        assert_eq!(manifest.actions.len(), 1);
    }

    #[test]
    fn required_needs_wait_and_an_undoable_phase() {
        assert!(validate_required(&RunPhase::AfterInstall, false, false).is_ok());
        assert!(validate_required(&RunPhase::AfterInstall, true, true).is_ok());
        assert!(validate_required(&RunPhase::BeforeUninstall, true, true).is_ok());
        assert!(validate_required(&RunPhase::AfterInstall, false, true).is_err());
        assert!(validate_required(&RunPhase::AfterUninstall, true, true).is_err());
    }

    #[test]
    fn test_is_reboot_exit_code() {
        assert!(is_reboot_exit_code(3010));
        assert!(is_reboot_exit_code(1641));
        assert!(!is_reboot_exit_code(0));
        assert!(!is_reboot_exit_code(1));
        assert!(!is_reboot_exit_code(3));
    }
}
