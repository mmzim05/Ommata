//! One window for all files: a second start hands its files to the ommata
//! already running and exits. The session bus says who that is: whoever owns
//! the name `NAME` runs, and the bus frees it when the process ends.

use eframe::egui;
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, OnceLock};
use zbus::blocking::{Connection, connection};
use zbus::fdo::RequestNameFlags;

const NAME: &str = "io.github.mmzim05.Ommata";
const OBJECT: &str = "/io/github/mmzim05/Ommata";
const INTERFACE: &str = "io.github.mmzim05.Ommata";

/// What a start turned out to be.
pub enum Claim {
    /// The only one, or one that couldn't tell: it opens a window.
    First(Option<Instance>),
    /// The running one has the files now.
    HandedOver,
}

/// This process as the one that others hand their files to.
pub struct Instance {
    connection: Connection,
    files: Receiver<Vec<PathBuf>>,
    window: Arc<OnceLock<egui::Context>>,
}

/// The side of `Instance` that the bus calls.
struct Service {
    sender: Sender<Vec<PathBuf>>,
    window: Arc<OnceLock<egui::Context>>,
}

#[zbus::interface(name = "io.github.mmzim05.Ommata")]
impl Service {
    /// Open the files at `paths`: one to view it, two to compare them, none
    /// to only point out the window. Bytes, since a path needn't be UTF-8.
    fn open(&self, paths: Vec<Vec<u8>>) {
        let paths = paths
            .into_iter()
            .map(|path| PathBuf::from(OsString::from_vec(path)))
            .collect();
        // The receiver lives as long as the app.
        let _ = self.sender.send(paths);
        if let Some(ctx) = self.window.get() {
            ctx.request_repaint();
        }
    }
}

/// Become the running ommata, or hand `files` to the one that is. Without a
/// session bus every start opens its own window.
pub fn claim(files: &[PathBuf]) -> Claim {
    let (sender, receiver) = channel();
    let window = Arc::new(OnceLock::new());
    let service = Service {
        sender,
        window: window.clone(),
    };
    let claimed = connection::Builder::session()
        .and_then(|builder| builder.serve_at(OBJECT, service)?.build())
        .and_then(|connection| {
            // Not with the builder's `name`: that waits in a queue for a
            // taken name and calls it a success.
            let flags = RequestNameFlags::DoNotQueue.into();
            connection.request_name_with_flags(NAME, flags)?;
            Ok(connection)
        });
    match claimed {
        Ok(connection) => Claim::First(Some(Instance {
            connection,
            files: receiver,
            window,
        })),
        Err(zbus::Error::NameTaken) => match hand_over(files) {
            Ok(()) => Claim::HandedOver,
            Err(error) => {
                eprintln!("ommata: the running window can't be reached: {error}");
                Claim::First(None)
            }
        },
        Err(error) => {
            eprintln!("ommata: files open in separate windows: {error}");
            Claim::First(None)
        }
    }
}

fn hand_over(files: &[PathBuf]) -> zbus::Result<()> {
    // The running one has another working directory.
    let paths: Vec<Vec<u8>> = files
        .iter()
        .map(|file| std::path::absolute(file).unwrap_or_else(|_| file.clone()))
        .map(|file| file.as_os_str().as_bytes().to_vec())
        .collect();
    Connection::session()?
        .call_method(Some(NAME), OBJECT, Some(INTERFACE), "Open", &(paths,))
        .map(drop)
}

impl Instance {
    /// Repaint `ctx` when files arrive.
    pub fn attach(&self, ctx: &egui::Context) {
        // Set once, by the only window.
        let _ = self.window.set(ctx.clone());
    }

    /// The files of each start since the last call.
    pub fn requests(&self) -> Vec<Vec<PathBuf>> {
        self.files.try_iter().collect()
    }

    /// Let the next start open its own window.
    pub fn release(self) {
        if let Err(error) = self.connection.release_name(NAME) {
            eprintln!("ommata: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a bus of its own, not to reach a real window:
    /// dbus-run-session -- cargo test second_start -- --ignored
    #[test]
    #[ignore]
    fn second_start_hands_its_files_over() {
        let Claim::First(Some(first)) = claim(&[]) else {
            panic!("nothing else runs on this bus");
        };
        // Not UTF-8, as a path may be.
        let file = PathBuf::from(OsString::from_vec(b"/tmp/caf\xe9.png".to_vec()));
        assert!(matches!(
            claim(std::slice::from_ref(&file)),
            Claim::HandedOver
        ));
        assert_eq!(first.requests(), [vec![file]]);

        // Before an update restarts ommata, the next start is on its own.
        first.release();
        assert!(matches!(claim(&[]), Claim::First(Some(_))));
    }
}
