//! Manual smoke test of the elevated run: shows the admin prompt (Touch ID
//! where available), and has root run a copy of this program as it would an
//! installer, which reports where it runs and whether anyone else can change
//! what is there.
//!
//! cargo +nightly run -p outto-macos --example elevate

#[cfg(target_os = "macos")]
fn main() {
    use outto_core::progress::StreamEvent;
    use outto_macos::elevation::{AuthPrompt, is_root, run_elevated};
    use outto_macos::trust;

    let args: Vec<String> = std::env::args().skip(1).collect();
    if is_root() {
        return report(&args);
    }

    let tmp = tempfile::tempdir().unwrap();
    let payload = tmp.path().join("payload");
    std::fs::write(&payload, "the payload").unwrap();
    let exe = std::env::current_exe().unwrap();
    trust::pin(&exe, &payload, tmp.path()).unwrap();

    let prompt = AuthPrompt::install("no.divvun.outto.example", "the outto elevation example");
    let outcome = run_elevated(Vec::new(), &prompt, |event| {
        if let StreamEvent::Log { message, .. } = event {
            println!("root: {message}");
        }
    });
    println!("outcome: {outcome:?}");
}

/// Tell the program that asked for the password, as an installer does.
#[cfg(target_os = "macos")]
fn report(args: &[String]) {
    use outto_core::callbacks::{InstallerCallbacks, LogLevel};
    use outto_core::progress::FileProgressCallbacks;
    use outto_macos::trust::only_root_can_change;

    let value = |name: &str| {
        let at = args.iter().position(|a| a == name).expect(name);
        args[at + 1].clone()
    };
    let started_by = value("--started-by").parse().unwrap();
    let progress = value("--progress-file");
    let callbacks = FileProgressCallbacks::create(progress.as_ref(), Some(started_by)).unwrap();
    let exe = std::env::current_exe().unwrap();
    let payload = exe.ancestors().nth(2).unwrap();
    let payload = payload.join("Resources/payload.box");
    for (what, path) in [
        ("program", exe),
        ("payload", payload),
        ("temporary folder", std::env::temp_dir()),
    ] {
        let line = format!(
            "{what}: {}, which only root can change: {}",
            path.display(),
            only_root_can_change(&path)
        );
        callbacks.on_log(LogLevel::Info, &line);
    }
    callbacks.write_finished(Ok(()));
}

#[cfg(not(target_os = "macos"))]
fn main() {}
