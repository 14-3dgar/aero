//! One browser per profile. The first `aero` started on a profile
//! listens on a socket named after it; later invocations (a link opened
//! from another program, with aero as the default browser) hand it their
//! address and exit, so one process owns the profile's session, history
//! and cookies. The address opens in a new tab of the running window.
use std::{
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
    time::Duration,
};

/// The longest address accepted over the socket.
const MAX_LINE: usize = 64 * 1024;

pub(super) enum Instance {
    /// This process runs the browser; addresses others hand over arrive
    /// on the receiver (an empty one asks for a new tab).
    Primary(Option<async_channel::Receiver<String>>),
    /// The running browser took the address: nothing more to do.
    Forwarded,
}

/// The socket of the browser running on `profile`: in the user's runtime
/// directory (socket paths are short; profile paths may not be).
fn socket(profile: &std::path::Path) -> PathBuf {
    // FNV-1a: stable across runs and builds.
    let hash = profile
        .to_string_lossy()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    let directory = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map_or_else(std::env::temp_dir, PathBuf::from);
    directory.join(format!("aero-{hash:016x}.sock"))
}

/// Hands `address` to the browser already running on this profile, or
/// becomes that browser.
pub(super) fn claim(address: &str) -> Instance {
    if std::env::var_os("AERO_NEW_INSTANCE").is_some() {
        return Instance::Primary(None);
    }
    let Some(profile) = aero::profile::directory() else {
        return Instance::Primary(None);
    };
    let path = socket(&profile);
    if let Ok(stream) = UnixStream::connect(&path)
        && forward(stream, address).is_ok()
    {
        return Instance::Forwarded;
    }
    // Nobody answers: a socket left by a browser that ended is stale.
    let _ = std::fs::remove_file(&path);
    let listener = match UnixListener::bind(&path) {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("aero: cannot listen on {}: {error}", path.display());
            return Instance::Primary(None);
        }
    };
    let (sender, receiver) = async_channel::unbounded();
    let spawned = std::thread::Builder::new()
        .name("aero-instance".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                if let Some(address) = receive(stream)
                    && sender.send_blocking(address).is_err()
                {
                    break;
                }
            }
        });
    if spawned.is_err() {
        return Instance::Primary(None);
    }
    Instance::Primary(Some(receiver))
}

fn forward(mut stream: UnixStream, address: &str) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    writeln!(stream, "{}", address.replace('\n', ""))?;
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer)?;
    if answer.trim() == "ok" {
        Ok(())
    } else {
        Err(std::io::Error::other(
            "the running browser did not take the address",
        ))
    }
}

fn receive(stream: UnixStream) -> Option<String> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut reader = BufReader::new(stream.try_clone().ok()?).take(MAX_LINE as u64);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut stream = stream;
    writeln!(stream, "ok").ok()?;
    Some(line.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_instance_forwards_its_address() {
        let directory = std::env::temp_dir().join(format!("aero-instance-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("test.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            receive(stream)
        });
        forward(
            UnixStream::connect(&path).unwrap(),
            "https://example.test/a",
        )
        .unwrap();
        assert_eq!(
            server.join().unwrap().as_deref(),
            Some("https://example.test/a")
        );
        std::fs::remove_dir_all(&directory).unwrap();
        assert_ne!(
            socket(std::path::Path::new("/a")),
            socket(std::path::Path::new("/b"))
        );
    }
}
