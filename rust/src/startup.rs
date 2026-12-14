use std::{
    env,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use clap::Subcommand;

const LABEL: &str = "com.korpseluv.osudash";
const MAX_DESCRIPTOR_BYTES: u64 = 64 * 1024;

#[derive(Clone, Copy, Debug, Subcommand)]
pub enum StartupAction {
    /// Start osu!dash automatically at future logins for this account.
    Install,
    /// Remove this account's osu!dash launch-at-login registration.
    Remove,
    /// Inspect this account's osu!dash launch-at-login registration.
    Status,
}

pub fn run(action: StartupAction) -> Result<String> {
    let executable = env::current_exe().context("find the installed osu!dash executable")?;
    let registration = Registration::for_account(executable)?;
    registration.apply(action)
}

#[derive(Clone, Copy)]
enum Format {
    #[cfg(any(target_os = "macos", test))]
    LaunchAgent,
    #[cfg(any(target_os = "linux", test))]
    DesktopEntry,
    #[cfg(windows)]
    WindowsShortcut,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Absent,
    Current,
    Stale,
    Foreign,
}

struct Registration {
    executable: PathBuf,
    path: PathBuf,
    format: Format,
}

impl Registration {
    fn for_account(executable: PathBuf) -> Result<Self> {
        #[cfg(target_os = "macos")]
        let (directory, format, extension) = (
            home()?.join("Library/LaunchAgents"),
            Format::LaunchAgent,
            "plist",
        );
        #[cfg(target_os = "linux")]
        let (directory, format, extension) = (
            match env::var_os("XDG_CONFIG_HOME").map(PathBuf::from) {
                Some(path) if path.is_absolute() => path,
                _ => home()?.join(".config"),
            }
            .join("autostart"),
            Format::DesktopEntry,
            "desktop",
        );
        #[cfg(windows)]
        let (directory, format, extension) = (
            windows::startup_directory()?,
            Format::WindowsShortcut,
            "lnk",
        );

        Ok(Self {
            executable,
            path: directory.join(format!("{LABEL}.{extension}")),
            format,
        })
    }

    fn apply(&self, action: StartupAction) -> Result<String> {
        let path = self.path.display();
        let state = self.state()?;
        match (action, state) {
            (StartupAction::Status, State::Current) => Ok(format!(
                "Launch at login is registered for this executable at {path}."
            )),
            (StartupAction::Status, State::Absent) | (StartupAction::Remove, State::Absent) => {
                Ok("Launch at login has no osu!dash registration.".to_owned())
            }
            (StartupAction::Status, State::Stale) => Ok(format!(
                "The osu!dash registration at {path} has different settings or an older executable path."
            )),
            (StartupAction::Status, State::Foreign) => Ok(format!("Another file occupies {path}.")),
            (StartupAction::Install, State::Absent) => {
                self.install()?;
                Ok(format!(
                    "Registered osu!dash to start at your next login. Registration at {path}."
                ))
            }
            (StartupAction::Install, State::Current) => {
                Ok(format!("Launch at login is already registered at {path}."))
            }
            (StartupAction::Install, State::Stale) => bail!(
                "The registration at {path} differs. Run 'osudash startup remove' before reinstalling."
            ),
            (StartupAction::Install | StartupAction::Remove, State::Foreign) => {
                bail!("Another file occupies {path}. Move it to register osu!dash here.")
            }
            (StartupAction::Remove, State::Current | State::Stale) => {
                fs::remove_file(&self.path).with_context(|| {
                    format!("remove the launch-at-login registration at {path}")
                })?;
                Ok(format!(
                    "Removed the osu!dash registration at {path}. The change applies to future logins."
                ))
            }
        }
    }

    fn state(&self) -> Result<State> {
        match fs::symlink_metadata(&self.path) {
            Ok(metadata) if !metadata.is_file() || metadata.len() > MAX_DESCRIPTOR_BYTES => {
                return Ok(State::Foreign);
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(State::Absent),
            Err(error) => return Err(error).context("inspect the launch-at-login descriptor"),
        }

        match self.format {
            #[cfg(windows)]
            Format::WindowsShortcut => windows::status(&self.path, &self.executable),
            #[cfg(any(not(windows), test))]
            _ => self.text_state(),
        }
    }

    #[cfg(any(not(windows), test))]
    fn text_state(&self) -> Result<State> {
        let bytes = read_descriptor(&self.path)?;
        Ok(if bytes == self.render()?.as_bytes() {
            State::Current
        } else if std::str::from_utf8(&bytes).is_ok_and(|content| {
            content
                .lines()
                .any(|line| is_ownership_marker(self.format, line))
        }) {
            State::Stale
        } else {
            State::Foreign
        })
    }

    fn install(&self) -> Result<()> {
        ensure!(
            self.executable.is_absolute() && self.executable.is_file(),
            "place the osu!dash executable at a permanent location before registering it"
        );
        let directory = self
            .path
            .parent()
            .context("find the registration directory")?;
        fs::create_dir_all(directory).context("create the launch-at-login directory")?;
        let bytes = match self.format {
            #[cfg(windows)]
            Format::WindowsShortcut => windows::create(&self.executable)?,
            #[cfg(any(not(windows), test))]
            _ => self.render()?.into_bytes(),
        };

        let mut pending = tempfile::NamedTempFile::new_in(directory)
            .context("create a temporary launch-at-login descriptor")?;
        pending.write_all(&bytes)?;
        pending.as_file().sync_all()?;
        pending
            .persist_noclobber(&self.path)
            .map_err(|error| error.error)
            .context("save the launch-at-login registration without overwriting existing files")?;
        Ok(())
    }

    #[cfg(any(not(windows), test))]
    fn render(&self) -> Result<String> {
        let executable = self
            .executable
            .to_str()
            .context("the executable path must be UTF-8")?;
        ensure!(
            !executable.chars().any(char::is_control),
            "the executable path contains a control character"
        );
        match self.format {
            #[cfg(any(target_os = "macos", test))]
            Format::LaunchAgent => Ok(launch_agent(executable)),
            #[cfg(any(target_os = "linux", test))]
            Format::DesktopEntry => Ok(desktop_entry(executable)),
            #[cfg(windows)]
            Format::WindowsShortcut => bail!("a Windows shortcut is a binary descriptor"),
        }
    }
}

fn read_descriptor(path: &Path) -> Result<Vec<u8>> {
    let file = File::open(path).context("read the launch-at-login descriptor")?;
    let mut buffer = Vec::new();
    file.take(MAX_DESCRIPTOR_BYTES + 1)
        .read_to_end(&mut buffer)?;
    ensure!(
        buffer.len() as u64 <= MAX_DESCRIPTOR_BYTES,
        "the launch-at-login descriptor exceeds the size limit"
    );
    Ok(buffer)
}

#[cfg(unix)]
fn home() -> Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .context("find the current account's home directory")
}

#[cfg(any(not(windows), test))]
fn is_ownership_marker(format: Format, line: &str) -> bool {
    match format {
        #[cfg(any(target_os = "macos", test))]
        Format::LaunchAgent => line == PLIST_MARKER,
        #[cfg(any(target_os = "linux", test))]
        Format::DesktopEntry => line == DESKTOP_MARKER,
        #[cfg(windows)]
        Format::WindowsShortcut => false,
    }
}

#[cfg(any(target_os = "macos", test))]
const PLIST_MARKER: &str = "<!-- Managed by osu!dash startup v1 -->";

#[cfg(any(target_os = "macos", test))]
fn launch_agent(executable: &str) -> String {
    let escaped = executable
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
{PLIST_MARKER}
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{escaped}</string>
    <string>serve</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>LimitLoadToSessionType</key>
  <string>Aqua</string>
</dict>
</plist>
"#
    )
}

#[cfg(any(target_os = "linux", test))]
const DESKTOP_MARKER: &str = "X-Osudash-Managed=true";

#[cfg(any(target_os = "linux", test))]
fn desktop_entry(executable: &str) -> String {
    // Desktop-entry string decoding consumes one layer before Exec quoting.
    let mut escaped = String::new();
    for character in executable.chars() {
        match character {
            '\\' => escaped.push_str(r"\\\\"),
            '"' | '$' | '`' => {
                escaped.push_str(r"\\");
                escaped.push(character);
            }
            '%' => escaped.push_str("%%"),
            _ => escaped.push(character),
        }
    }
    format!(
        "[Desktop Entry]\nType=Application\nName=osu!dash\nExec=\"{escaped}\" serve\nTerminal=false\n{DESKTOP_MARKER}\n"
    )
}

#[cfg(windows)]
mod windows {
    use std::process::Command;

    use super::*;

    const MARKER: &str = "Managed by osu!dash startup v1";
    const LOOKUP: &str = r#"
[Console]::OutputEncoding = New-Object Text.UTF8Encoding($false)
[Environment]::GetFolderPath([Environment+SpecialFolder]::Startup, [Environment+SpecialFolderOption]::DoNotVerify)
"#;
    const CREATE: &str = r#"
$ErrorActionPreference = 'Stop'
$shell = New-Object -ComObject WScript.Shell
$link = $shell.CreateShortcut($env:OSUDASH_STARTUP_SHORTCUT)
$link.TargetPath = $env:OSUDASH_STARTUP_BINARY
$link.Arguments = 'serve'
$link.Description = $env:OSUDASH_STARTUP_MARKER
$link.WorkingDirectory = [IO.Path]::GetDirectoryName($env:OSUDASH_STARTUP_BINARY)
$link.WindowStyle = 7
$link.Save()
"#;
    const STATUS: &str = r#"
$ErrorActionPreference = 'Stop'
$shell = New-Object -ComObject WScript.Shell
try { $link = $shell.CreateShortcut($env:OSUDASH_STARTUP_SHORTCUT) }
catch { 'foreign'; exit 0 }
if ($link.Description -cne $env:OSUDASH_STARTUP_MARKER) { 'foreign'; exit 0 }
if ($link.TargetPath -ieq $env:OSUDASH_STARTUP_BINARY -and
    $link.Arguments -ceq 'serve' -and
    $link.WorkingDirectory -ieq [IO.Path]::GetDirectoryName($env:OSUDASH_STARTUP_BINARY)) {
    'current'
} else { 'stale' }
"#;

    pub(super) fn startup_directory() -> Result<PathBuf> {
        let output = powershell(LOOKUP, None)?;
        let directory = PathBuf::from(output.trim_end_matches(['\r', '\n']));
        ensure!(
            directory.is_absolute(),
            "find the current account's Startup folder"
        );
        Ok(directory)
    }

    pub(super) fn status(shortcut: &Path, binary: &Path) -> Result<State> {
        let output = powershell(STATUS, Some((shortcut, binary)))?;
        match output.trim() {
            "current" => Ok(State::Current),
            "stale" => Ok(State::Stale),
            "foreign" => Ok(State::Foreign),
            _ => bail!("PowerShell could not inspect the current account's Startup shortcut"),
        }
    }

    pub(super) fn create(executable: &Path) -> Result<Vec<u8>> {
        let temporary =
            tempfile::tempdir().context("create a temporary Startup shortcut directory")?;
        let shortcut = temporary.path().join("osudash.lnk");
        powershell(CREATE, Some((&shortcut, executable)))?;
        read_descriptor(&shortcut)
    }

    fn powershell(script: &str, paths: Option<(&Path, &Path)>) -> Result<String> {
        let windows = env::var_os("SystemRoot").context("find the Windows system directory")?;
        let executable =
            PathBuf::from(windows).join("System32/WindowsPowerShell/v1.0/powershell.exe");
        let mut command = Command::new(executable);
        command.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            script,
        ]);
        if let Some((shortcut, binary)) = paths {
            command
                .env("OSUDASH_STARTUP_SHORTCUT", shortcut)
                .env("OSUDASH_STARTUP_BINARY", binary)
                .env("OSUDASH_STARTUP_MARKER", MARKER);
        }
        let output = command
            .output()
            .context("run the Windows Startup shortcut command")?;
        ensure!(
            output.status.success(),
            "Windows Startup shortcut command failed"
        );
        String::from_utf8(output.stdout).context("read the Windows Startup shortcut result")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_uses_executable_path_and_never_replaces_unmanaged_files() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let executable = temp.path().join("osu!dash with spaces");
        fs::write(&executable, "fixture only")?;
        let registration = Registration {
            executable,
            path: temp.path().join("autostart").join("local.desktop"),
            format: Format::DesktopEntry,
        };
        assert!(registration.state()? == State::Absent);
        assert!(
            registration
                .apply(StartupAction::Status)?
                .contains("no osu!dash")
        );
        assert!(!registration.path.parent().unwrap().exists());

        registration.apply(StartupAction::Install)?;
        assert!(registration.state()? == State::Current);
        let installed = fs::read(&registration.path)?;
        assert!(
            registration
                .apply(StartupAction::Install)?
                .contains("already")
        );
        assert_eq!(fs::read(&registration.path)?, installed);

        let other_binary = Registration {
            executable: temp.path().join("moved"),
            path: registration.path.clone(),
            format: Format::DesktopEntry,
        };
        assert!(other_binary.state()? == State::Stale);
        assert!(other_binary.apply(StartupAction::Install).is_err());
        assert_eq!(fs::read(&registration.path)?, installed);

        fs::write(&registration.path, "unrelated file")?;
        assert!(registration.state()? == State::Foreign);
        assert!(registration.apply(StartupAction::Install).is_err());
        assert!(registration.apply(StartupAction::Remove).is_err());
        assert_eq!(fs::read(&registration.path)?, b"unrelated file");

        fs::write(&registration.path, installed)?;
        registration.apply(StartupAction::Remove)?;
        registration.apply(StartupAction::Remove)?;
        assert!(!registration.path.exists());
        Ok(())
    }

    #[test]
    fn escapes_launch_agent_xml_and_desktop_exec_arguments() {
        let mac = launch_agent("/my app/<&>\"'/osudash");
        assert!(mac.contains("<string>/my app/&lt;&amp;&gt;&quot;&apos;/osudash</string>"));
        assert!(mac.contains("<string>serve</string>"));
        let linux = desktop_entry(r#"/my app/\$`"%/osudash"#);
        assert!(linux.contains(r#"Exec="/my app/\\\\\\$\\`\\"%%/osudash" serve"#));
    }
}
