//! Privilege detection and self-elevation through Authorization Services.
//!
//! The privileged work runs in a one-shot launchd job submitted to the system
//! domain with `SMJobSubmit`, authorized by an app-specific right backed by the
//! `authenticate-admin` rule. This is the path Sparkle 2 uses for privileged
//! installs; unlike `osascript ... with administrator privileges` (which asks
//! for `system.privilege.admin`), authd allows Touch ID for it.
//!
//! What the job runs is up to [`crate::trust`], so that no other program of
//! the user's can put something else in its place.
//!
//! The job isn't our child, so it can't inherit pipes: it streams progress by
//! appending JSON lines to a file the unprivileged process tails, and its exit
//! is observed through launchd's job dictionary.

use std::ffi::{CStr, CString};
use std::path::Path;
use std::ptr;
use std::time::{Duration, Instant};

use core_foundation::array::CFArray;
use core_foundation::base::{CFType, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::error::{CFError, CFErrorRef};
use core_foundation::number::CFNumber;
use core_foundation::string::{CFString, CFStringRef};
use outto_core::callbacks::InstallerCallbacks;
use outto_core::error::{InstallerError, InstallerResult};
use outto_core::exit::Failure;
use outto_core::progress::{StreamEvent, StreamLine, Tail};

use crate::config::RequiredPrivileges;

/// True if the current process is running as root.
pub fn is_root() -> bool {
    // SAFETY: `geteuid` has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

/// Decide whether an install needs elevation given the TOML `required` setting
/// and the resolved install directory. `system_roots` is a list of paths that
/// require root to write into; any install path under one of them forces
/// elevation.
pub fn needs_elevation(
    required: &RequiredPrivileges,
    install_dir: &Path,
    system_roots: &[&str],
) -> bool {
    if is_root() {
        return false;
    }
    match required {
        RequiredPrivileges::Admin => true,
        RequiredPrivileges::User => false,
        RequiredPrivileges::Auto => system_roots
            .iter()
            .any(|root| install_dir.starts_with(root)),
    }
}

/// Default set of paths that need root to modify.
pub const DEFAULT_SYSTEM_ROOTS: &[&str] = &[
    "/Library",
    "/usr/local",
    "/Library/LaunchDaemons",
    "/Library/LaunchAgents",
    "/Applications", // technically admin on single-user macs, but writable; treat as user by default
    "/System",
    "/private",
];

/// Wording of the admin prompt, and the authorization-database right that
/// carries it.
///
/// authd stores the prompt text the first time a right is registered and
/// keeps serving that cached text afterwards, so the right name has to change
/// whenever the wording does (bump `RIGHT_VERSION`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthPrompt {
    right_name: String,
    message: String,
}

const RIGHT_VERSION: &str = "v1";

impl AuthPrompt {
    pub fn install(package_id: &str, package_name: &str) -> Self {
        Self::new(
            package_id,
            "install",
            format!("The installer wants permission to install {package_name}."),
        )
    }

    pub fn uninstall(package_id: &str, package_name: &str) -> Self {
        Self::new(
            package_id,
            "uninstall",
            format!("The uninstaller wants permission to remove {package_name}."),
        )
    }

    fn new(package_id: &str, verb: &str, message: String) -> Self {
        let id: String = package_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        Self {
            right_name: format!("no.divvun.outto.{id}.{verb}.{RIGHT_VERSION}"),
            message,
        }
    }
}

#[allow(non_upper_case_globals, non_snake_case)]
mod ffi {
    use std::ffi::{CStr, c_char, c_void};

    use core_foundation::base::{CFIndex, CFTypeRef};
    use core_foundation::dictionary::CFDictionaryRef;
    use core_foundation::error::CFErrorRef;
    use core_foundation::string::CFStringRef;

    pub type OSStatus = i32;
    pub type AuthorizationRef = *mut c_void;
    pub type AuthorizationFlags = u32;

    #[repr(C)]
    pub struct AuthorizationItem {
        pub name: *const c_char,
        pub value_length: usize,
        pub value: *mut c_void,
        pub flags: u32,
    }

    #[repr(C)]
    pub struct AuthorizationItemSet {
        pub count: u32,
        pub items: *mut AuthorizationItem,
    }

    pub const errAuthorizationSuccess: OSStatus = 0;
    pub const errAuthorizationDenied: OSStatus = -60005;
    pub const errAuthorizationCanceled: OSStatus = -60006;

    pub const kAuthorizationFlagDefaults: AuthorizationFlags = 0;
    pub const kAuthorizationFlagInteractionAllowed: AuthorizationFlags = 1 << 0;
    pub const kAuthorizationFlagExtendRights: AuthorizationFlags = 1 << 1;

    pub const kAuthorizationRuleAuthenticateAsAdmin: &str = "authenticate-admin";
    pub const kSMRightModifySystemDaemons: &CStr = c"com.apple.ServiceManagement.daemons.modify";
    pub const kSMErrorJobNotFound: CFIndex = 6;

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        pub fn AuthorizationCreate(
            rights: *const AuthorizationItemSet,
            environment: *const AuthorizationItemSet,
            flags: AuthorizationFlags,
            authorization: *mut AuthorizationRef,
        ) -> OSStatus;
        pub fn AuthorizationFree(
            authorization: AuthorizationRef,
            flags: AuthorizationFlags,
        ) -> OSStatus;
        pub fn AuthorizationCopyRights(
            authorization: AuthorizationRef,
            rights: *const AuthorizationItemSet,
            environment: *const AuthorizationItemSet,
            flags: AuthorizationFlags,
            authorized_rights: *mut *mut AuthorizationItemSet,
        ) -> OSStatus;
        pub fn AuthorizationRightGet(
            right_name: *const c_char,
            right_definition: *mut CFDictionaryRef,
        ) -> OSStatus;
        pub fn AuthorizationRightSet(
            authorization: AuthorizationRef,
            right_name: *const c_char,
            right_definition: CFTypeRef,
            description_key: CFStringRef,
            bundle: *const c_void,
            locale_table_name: CFStringRef,
        ) -> OSStatus;
    }

    #[link(name = "ServiceManagement", kind = "framework")]
    unsafe extern "C" {
        pub static kSMDomainSystemLaunchd: CFStringRef;
        #[cfg(test)]
        pub static kSMDomainUserLaunchd: CFStringRef;
        pub fn SMJobSubmit(
            domain: CFStringRef,
            job: CFDictionaryRef,
            auth: AuthorizationRef,
            out_error: *mut CFErrorRef,
        ) -> u8;
        pub fn SMJobRemove(
            domain: CFStringRef,
            label: CFStringRef,
            auth: AuthorizationRef,
            wait: u8,
            out_error: *mut CFErrorRef,
        ) -> u8;
        pub fn SMJobCopyDictionary(domain: CFStringRef, label: CFStringRef) -> CFDictionaryRef;
    }
}

/// An owned `AuthorizationRef`.
struct Authorization(ffi::AuthorizationRef);

impl Authorization {
    fn create() -> InstallerResult<Self> {
        let mut auth: ffi::AuthorizationRef = ptr::null_mut();
        // SAFETY: null rights/environment are permitted; `auth` is a valid out-pointer.
        let status = unsafe {
            ffi::AuthorizationCreate(
                ptr::null(),
                ptr::null(),
                ffi::kAuthorizationFlagDefaults,
                &mut auth,
            )
        };
        if status != ffi::errAuthorizationSuccess {
            return Err(InstallerError::Other(format!(
                "AuthorizationCreate failed: OSStatus {status}"
            )));
        }
        Ok(Self(auth))
    }

    fn copy_right(&self, right: &CStr, flags: ffi::AuthorizationFlags) -> ffi::OSStatus {
        let mut item = ffi::AuthorizationItem {
            name: right.as_ptr(),
            value_length: 0,
            value: ptr::null_mut(),
            flags: 0,
        };
        let rights = ffi::AuthorizationItemSet {
            count: 1,
            items: &mut item,
        };
        let environment = ffi::AuthorizationItemSet {
            count: 0,
            items: ptr::null_mut(),
        };
        // SAFETY: `item` outlives the call; a null out-pointer is permitted.
        unsafe {
            ffi::AuthorizationCopyRights(self.0, &rights, &environment, flags, ptr::null_mut())
        }
    }

    /// Make sure our custom right exists in the authorization database,
    /// registering it with the `authenticate-admin` rule if not. Returns false
    /// if it is still unusable.
    fn ensure_right(&self, right: &CStr, message: &str) -> bool {
        // SAFETY: a null definition out-pointer is permitted.
        if unsafe { ffi::AuthorizationRightGet(right.as_ptr(), ptr::null_mut()) }
            == ffi::errAuthorizationSuccess
        {
            return true;
        }
        let rule = CFString::from_static_string(ffi::kAuthorizationRuleAuthenticateAsAdmin);
        let description = CFString::new(message);
        // SAFETY: all pointers are valid for the call; bundle/table may be null.
        let status = unsafe {
            ffi::AuthorizationRightSet(
                self.0,
                right.as_ptr(),
                rule.as_CFTypeRef(),
                description.as_concrete_TypeRef(),
                ptr::null(),
                ptr::null(),
            )
        };
        status == ffi::errAuthorizationSuccess
    }
}

impl Drop for Authorization {
    fn drop(&mut self) {
        // SAFETY: `self.0` came from a successful AuthorizationCreate.
        unsafe { ffi::AuthorizationFree(self.0, ffi::kAuthorizationFlagDefaults) };
    }
}

/// Ask the user for admin rights. `None` means they cancelled the prompt.
///
/// This is Sparkle 2's sequence: request an app-specific right backed by the
/// `authenticate-admin` rule with `ExtendRights | InteractionAllowed`, then
/// hand the same `AuthorizationRef` to `SMJobSubmit`. Unlike
/// `system.privilege.admin` (`AuthorizationExecuteWithPrivileges`, and what
/// `osascript ... with administrator privileges` asks for) and
/// `com.apple.ServiceManagement.blesshelper` (`SMJobBless`), authd lets this
/// path be satisfied with Touch ID.
fn authorize(prompt: &AuthPrompt) -> InstallerResult<Option<Authorization>> {
    let auth = Authorization::create()?;
    let custom = CString::new(prompt.right_name.as_str())
        .map_err(|_| InstallerError::Other("authorization right name contains NUL".into()))?;
    // Requesting the Service Management right directly still works, just
    // with the generic system wording.
    let right: &CStr = if auth.ensure_right(&custom, &prompt.message) {
        &custom
    } else {
        ffi::kSMRightModifySystemDaemons
    };
    match auth.copy_right(
        right,
        ffi::kAuthorizationFlagInteractionAllowed | ffi::kAuthorizationFlagExtendRights,
    ) {
        ffi::errAuthorizationSuccess => Ok(Some(auth)),
        ffi::errAuthorizationCanceled => Ok(None),
        ffi::errAuthorizationDenied => Err(InstallerError::ElevationRequired(
            "administrator authorization was denied".into(),
        )),
        status => Err(InstallerError::Other(format!(
            "AuthorizationCopyRights failed: OSStatus {status}"
        ))),
    }
}

/// launchd label of the one-shot root job. Fixed (as in Sparkle) so a dead job
/// left behind by a previous run gets cleared before the next submit.
const JOB_LABEL: &str = "no.divvun.outto.elevated";

/// How long to wait for launchd to start the job before giving up.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(30);

/// Environment the root job inherits from the user session. launchd jobs start
/// with an empty environment, and `#{home}` is resolved from this. Not
/// `TMPDIR`: that is a folder of the user's.
const PASSTHROUGH_ENV: &[&str] = &["HOME", "USER", "LOGNAME", "LANG"];

/// The launchd domain to run a job in, with the authorization to do so.
#[derive(Clone, Copy)]
struct Domain {
    name: CFStringRef,
    auth: ffi::AuthorizationRef,
}

impl Domain {
    fn system(auth: &Authorization) -> Self {
        Self {
            // SAFETY: an immutable framework constant.
            name: unsafe { ffi::kSMDomainSystemLaunchd },
            auth: auth.0,
        }
    }
}

struct JobState {
    pid: Option<i64>,
    last_exit_status: Option<i64>,
}

/// Snapshot the job from launchd; `None` if it isn't loaded.
fn copy_job_state(domain: Domain, label: &CFString) -> Option<JobState> {
    // SAFETY: both arguments are valid CFStrings.
    let dict = unsafe { ffi::SMJobCopyDictionary(domain.name, label.as_concrete_TypeRef()) };
    if dict.is_null() {
        return None;
    }
    // SAFETY: SMJobCopyDictionary follows the create rule.
    let dict: CFDictionary<CFString, CFType> =
        unsafe { CFDictionary::wrap_under_create_rule(dict) };
    let number = |key: &'static str| {
        dict.find(CFString::from_static_string(key))
            .and_then(|v| v.downcast::<CFNumber>())
            .and_then(|n| n.to_i64())
    };
    Some(JobState {
        pid: number("PID"),
        last_exit_status: number("LastExitStatus"),
    })
}

fn take_cf_error(err: CFErrorRef) -> Option<CFError> {
    // SAFETY: SM out-errors follow the create rule.
    (!err.is_null()).then(|| unsafe { CFError::wrap_under_create_rule(err) })
}

fn remove_job(domain: Domain, label: &CFString, wait: bool) -> Result<(), CFError> {
    let mut err: CFErrorRef = ptr::null_mut();
    // SAFETY: all pointers are valid; `err` is a valid out-pointer.
    let ok = unsafe {
        ffi::SMJobRemove(
            domain.name,
            label.as_concrete_TypeRef(),
            domain.auth,
            wait as u8,
            &mut err,
        )
    };
    match take_cf_error(err) {
        Some(e) if ok == 0 => Err(e),
        _ => Ok(()),
    }
}

/// Submit `program_args` as a one-shot job in `domain`. Its stderr goes
/// nowhere: launchd would open a file for it as root, by a path that the user
/// could have made lead anywhere.
fn submit_job(domain: Domain, label: &CFString, program_args: &[String]) -> InstallerResult<()> {
    if let Err(e) = remove_job(domain, label, true) {
        if e.code() != ffi::kSMErrorJobNotFound {
            return Err(InstallerError::Other(format!(
                "can't remove stale elevated job: {}",
                e.description()
            )));
        }
    }

    let args: Vec<CFString> = program_args.iter().map(|a| CFString::new(a)).collect();
    let env: Vec<(CFString, CFString)> = PASSTHROUGH_ENV
        .iter()
        .filter_map(|k| {
            let v = std::env::var(k).ok()?;
            Some((CFString::from_static_string(k), CFString::new(&v)))
        })
        .collect();
    let key = CFString::from_static_string;
    let job = CFDictionary::from_CFType_pairs(&[
        (key("Label"), label.as_CFType()),
        (
            key("ProgramArguments"),
            CFArray::from_CFTypes(&args).as_CFType(),
        ),
        (
            key("EnvironmentVariables"),
            CFDictionary::from_CFType_pairs(&env).as_CFType(),
        ),
        (key("RunAtLoad"), CFBoolean::true_value().as_CFType()),
        (key("LaunchOnlyOnce"), CFBoolean::true_value().as_CFType()),
        (
            key("EnableTransactions"),
            CFBoolean::false_value().as_CFType(),
        ),
        (key("ProcessType"), key("Interactive").as_CFType()),
        (key("Nice"), CFNumber::from(0i32).as_CFType()),
    ]);

    let mut err: CFErrorRef = ptr::null_mut();
    // SMJobSubmit is deprecated, but it is the only public API that runs a
    // non-permanent root helper with a caller-supplied AuthorizationRef.
    // SAFETY: all pointers are valid; `err` is a valid out-pointer.
    let ok = unsafe {
        ffi::SMJobSubmit(
            domain.name,
            job.as_concrete_TypeRef(),
            domain.auth,
            &mut err,
        )
    };
    if ok == 0 {
        let reason = take_cf_error(err)
            .map(|e| e.description().to_string())
            .unwrap_or_else(|| "unknown error".into());
        return Err(InstallerError::Other(format!(
            "SMJobSubmit failed: {reason}"
        )));
    }
    Ok(())
}

/// Re-run the current command line as root, forwarding the elevated run's
/// progress and log events to `callbacks`. Returns the elevated run's result.
pub fn elevate_self(
    prompt: &AuthPrompt,
    callbacks: &dyn InstallerCallbacks,
) -> InstallerResult<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let outcome = run_elevated(args, prompt, |ev| match ev {
        StreamEvent::Progress {
            phase,
            current,
            total,
        } => callbacks.on_progress(&phase, current, total),
        StreamEvent::Log { level, message } => callbacks.on_log(level, &message),
        StreamEvent::RebootRequired => callbacks.on_reboot_required(),
    })?;
    match outcome {
        ElevatedOutcome::Completed(Ok(())) => Ok(()),
        ElevatedOutcome::Completed(Err(failure)) => Err(InstallerError::Elevated(failure)),
        ElevatedOutcome::AuthCancelled => Err(InstallerError::ElevationRequired(
            "the administrator authorization prompt was cancelled".into(),
        )),
    }
}

// --- Progress streaming between an unprivileged GUI and an elevated child ---
//
// The GUI process stays unprivileged (it owns the window); the elevated job
// runs the actual install/uninstall headlessly and reports progress through
// a progress file (`outto_core::progress`) that the parent tails.

/// How an elevated child run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ElevatedOutcome {
    /// The child ran; the result is the install/uninstall result.
    Completed(Result<(), Failure>),
    /// The user dismissed the macOS authorization prompt; nothing ran.
    AuthCancelled,
}

/// Run this installer or uninstaller as root with `args`, as
/// [`crate::trust`] says, forwarding each event it streams to `on_event`
/// until it exits. Blocks; call from a worker thread.
pub fn run_elevated(
    args: Vec<String>,
    prompt: &AuthPrompt,
    on_event: impl FnMut(StreamEvent),
) -> InstallerResult<ElevatedOutcome> {
    // Before the password, which nothing could be done with after an error.
    let tmp = tempfile::Builder::new()
        .prefix("outto-elevated")
        .tempdir()
        .map_err(|e| InstallerError::Other(format!("can't create temp dir: {e}")))?;
    let progress_path = tmp.path().join("progress.jsonl");
    let program_args = crate::trust::root_command(&with_progress(args, &progress_path)?)?;

    let Some(auth) = authorize(prompt)? else {
        return Ok(ElevatedOutcome::AuthCancelled);
    };
    let label = CFString::from_static_string(JOB_LABEL);
    let result = run_job(
        Domain::system(&auth),
        &label,
        &program_args,
        &progress_path,
        on_event,
    )?;

    // launchd keeps a LaunchOnlyOnce job loaded after it exits. Unload it now
    // if the credential is still live without showing UI; otherwise the next
    // run clears it before submitting.
    if auth.copy_right(
        ffi::kSMRightModifySystemDaemons,
        ffi::kAuthorizationFlagExtendRights,
    ) == ffi::errAuthorizationSuccess
    {
        let _ = remove_job(Domain::system(&auth), &label, false);
    }
    Ok(ElevatedOutcome::Completed(result))
}

/// Create the file at `progress_path` for the job to append to, and add to
/// `args` where it is and whose it is ([`outto_core::handed_over`]).
fn with_progress(mut args: Vec<String>, progress_path: &Path) -> InstallerResult<Vec<String>> {
    std::fs::write(progress_path, b"").map_err(|e| {
        InstallerError::Other(format!(
            "can't create progress file {}: {e}",
            progress_path.display()
        ))
    })?;
    args.push("--progress-file".into());
    args.push(crate::trust::utf8(progress_path)?);
    args.push("--started-by".into());
    // SAFETY: `getuid` has no preconditions.
    args.push(unsafe { libc::getuid() }.to_string());
    Ok(args)
}

/// Run `program_args` as a job, tailing `progress_path` until it exits.
///
/// The job is launchd's rather than our child, so its end is observed through
/// launchd (`PID`, or the whole job, disappearing). A `finished` event from
/// the job is its result; without one it failed.
fn run_job(
    domain: Domain,
    label: &CFString,
    program_args: &[String],
    progress_path: &Path,
    mut on_event: impl FnMut(StreamEvent),
) -> InstallerResult<Result<(), Failure>> {
    if let Some(JobState { pid: Some(pid), .. }) = copy_job_state(domain, label) {
        return Err(InstallerError::Other(format!(
            "another elevated installer operation is already running (pid {pid})"
        )));
    }
    submit_job(domain, label, program_args)?;

    let mut tail = Tail::new();
    let mut finished: Option<Result<(), Failure>> = None;
    let mut heard = false;

    let mut pump = |finished: &mut Option<Result<(), Failure>>| {
        tail.drain(progress_path, |line| {
            heard = true;
            match line {
                StreamLine::Event(ev) => on_event(ev),
                StreamLine::Finished(result) => *finished = Some(result),
            }
        });
    };

    let submitted_at = Instant::now();
    let mut next_poll = submitted_at;
    let mut seen_running = false;
    let mut last_exit_status = None;
    loop {
        pump(&mut finished);
        if Instant::now() >= next_poll {
            next_poll = Instant::now() + Duration::from_millis(250);
            let Some(state) = copy_job_state(domain, label) else {
                // Removed out from under us; nothing more will happen.
                break;
            };
            if state.pid.is_some() {
                seen_running = true;
            } else {
                last_exit_status = state.last_exit_status;
                // 0 is also what a job has that has not started yet.
                let failed = last_exit_status.is_some_and(|status| status != 0);
                if seen_running
                    || finished.is_some()
                    || failed
                    || submitted_at.elapsed() > LAUNCH_TIMEOUT
                {
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // Catch anything written between the last poll and exit.
    pump(&mut finished);

    Ok(finished.unwrap_or_else(|| Err(Failure::failed(no_result(heard, last_exit_status)))))
}

/// Why a job may have ended without a result. It writes a line as soon as it
/// starts, so if none was `heard`, it was not what the user started that ran,
/// or nothing was. `status`, if launchd still has it, is what `wait` gives.
fn no_result(heard: bool, status: Option<i64>) -> String {
    use std::os::unix::process::ExitStatusExt;

    let status = status.map(|status| std::process::ExitStatus::from_raw(status as i32));
    let code = status.and_then(|status| status.code());
    let changed = "it was changed after it was opened. Download it again and start over";
    let not_copied = "it could not be copied to a folder of the administrator's. Is the disk full?";
    match (heard, code) {
        (false, Some(crate::trust::CHANGED)) => {
            format!("The installer was not run as administrator: {changed}")
        }
        (false, Some(crate::trust::NOT_COPIED)) => {
            format!("The installer was not run as administrator: {not_copied}")
        }
        (false, _) => format!(
            "The installer was not run as administrator, and changed nothing. Either {changed}; \
             or {not_copied}"
        ),
        (true, _) => match status {
            Some(status) => format!("The elevated process ended before it was done: {status}"),
            None => "The elevated process ended before it was done".to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The whole way of an elevated run but the password and root: the same
    /// job, in the user's own launchd domain, which asks for neither. Needs a
    /// login session and returns early without one.
    #[test]
    fn a_job_runs_the_pinned_installer_and_streams_its_result() {
        use crate::trust::tests::Installer;
        let domain = Domain {
            // SAFETY: an immutable framework constant.
            name: unsafe { ffi::kSMDomainUserLaunchd },
            auth: ptr::null_mut(),
        };
        let run = |installer: &Installer, name: &str| {
            let label = CFString::new(&format!(
                "no.divvun.outto-test.{name}-{}",
                std::process::id()
            ));
            let progress = installer.at("progress.jsonl");
            let args = vec!["0".to_string()];
            let args = with_progress(args, &progress).unwrap();
            let tmp = installer.at("tmp");
            let command = installer
                .pinned
                .command(tmp.to_str().unwrap(), &args)
                .unwrap();
            let mut events = Vec::new();
            let result = run_job(domain, &label, &command, &progress, |e| events.push(e));
            let _ = remove_job(domain, &label, true);
            let trace = std::fs::read_to_string(installer.at("trace")).unwrap_or_default();
            (result, events, trace)
        };

        let installer = Installer::new();
        std::fs::write(installer.at("go"), "").unwrap();
        let (result, events, trace) = run(&installer, "plain");
        let result = match result {
            Ok(result) => result,
            Err(e) => {
                eprintln!("no job in the user's launchd domain: {e}; skipping");
                return;
            }
        };
        assert!(trace.starts_with("args: 0 --progress-file "), "{trace}");
        assert!(trace.ends_with("own TMPDIR\nthe payload\n"), "{trace}");
        assert_eq!(result, Ok(()));
        let hello = StreamEvent::Log {
            level: outto_core::LogLevel::Info,
            message: "hello".into(),
        };
        assert_eq!(events, [hello]);

        let installer = Installer::new();
        std::fs::write(installer.at("go"), "").unwrap();
        std::fs::write(installer.at("staged/payload.box"), "changed").unwrap();
        let (result, _, trace) = run(&installer, "changed");
        assert_eq!(trace, "");
        let error = result.unwrap().unwrap_err().message;
        assert!(error.contains("changed after it was opened"), "{error}");
    }

    #[test]
    fn an_installer_without_a_result_says_why() {
        let changed = no_result(false, Some(i64::from(crate::trust::CHANGED) << 8));
        assert!(changed.contains("changed after") && !changed.contains("disk"));
        let full = no_result(false, Some(i64::from(crate::trust::NOT_COPIED) << 8));
        assert!(!full.contains("changed after") && full.contains("disk"));
        let killed = no_result(true, Some(9));
        assert!(killed.contains("signal: 9"), "{killed}");
    }

    #[test]
    fn test_is_root_returns_bool() {
        let _b: bool = is_root();
    }

    #[test]
    fn test_needs_elevation_user_scope() {
        let p = Path::new("/Users/test/Applications/MyApp.app");
        assert!(!needs_elevation(
            &RequiredPrivileges::User,
            p,
            DEFAULT_SYSTEM_ROOTS
        ));
    }

    #[test]
    fn test_needs_elevation_auto_system_scope() {
        let p = Path::new("/Library/LaunchDaemons");
        let expected = !is_root(); // true unless already root
        assert_eq!(
            needs_elevation(&RequiredPrivileges::Auto, p, DEFAULT_SYSTEM_ROOTS),
            expected
        );
    }

    #[test]
    fn test_needs_elevation_admin_always_unless_root() {
        let p = Path::new("/tmp");
        let expected = !is_root();
        assert_eq!(
            needs_elevation(&RequiredPrivileges::Admin, p, DEFAULT_SYSTEM_ROOTS),
            expected
        );
    }

    #[test]
    fn test_auth_prompt_right_name_is_sanitized() {
        let p = AuthPrompt::install("com.example/My App", "My App");
        assert_eq!(
            p.right_name,
            "no.divvun.outto.com.example-My-App.install.v1"
        );
        assert_eq!(
            p.message,
            "The installer wants permission to install My App."
        );
        let u = AuthPrompt::uninstall("com.example.app", "App");
        assert_eq!(u.right_name, "no.divvun.outto.com.example.app.uninstall.v1");
    }
}
