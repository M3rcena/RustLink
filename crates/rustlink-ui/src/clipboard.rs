use std::io::Write;
use std::process::{Command, Stdio};

/// Copies UTF-8 text to the Linux desktop clipboard using standard Wayland
/// (`wl-copy`) or X11 (`xclip`, `xsel`) utilities with zero extra dependencies.
pub(crate) fn copy_text(text: &str) -> Result<(), String> {
    let candidates: &[(&str, &[&str])] = &[
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
    ];

    for &(bin, args) in candidates {
        let Ok(mut child) = Command::new(bin)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            continue;
        };

        if let Some(mut stdin) = child.stdin.take()
            && stdin.write_all(text.as_bytes()).is_err()
        {
            continue;
        }
        // `wl-copy` forks a background clipboard owner on Wayland; waiting on
        // the initial process returns immediately with exit status 0.
        if let Ok(status) = child.wait()
            && status.success()
        {
            return Ok(());
        }
    }

    Err("Install wl-copy (Wayland) or xclip (X11) to enable clipboard copy".to_owned())
}
