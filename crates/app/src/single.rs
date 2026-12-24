//! One instance per user: starting the app again opens the running one's window.

use std::{
    io::{BufRead, BufReader, Read, Write},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use futures_channel::{mpsc::UnboundedSender, oneshot};
use interprocess::local_socket::{ListenerOptions, Name, prelude::*};

use crate::Outside;

fn name() -> std::io::Result<Name<'static>> {
    let user = std::env::var("USERNAME").or_else(|_| std::env::var("USER")).unwrap_or_default();
    #[cfg(windows)]
    {
        use interprocess::local_socket::GenericNamespaced;
        format!("tvlink-app-{user}").to_ns_name::<GenericNamespaced>()
    }
    #[cfg(unix)]
    {
        use interprocess::local_socket::GenericFilePath;
        let dir = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, Into::into);
        dir.join(format!("tvlink-app-{user}.sock")).into_os_string().to_fs_name::<GenericFilePath>()
    }
}

/// Returns false when another instance is running and has been told to open.
pub fn claim(send: UnboundedSender<Outside>) -> bool {
    let Ok(ours) = name() else { return true };
    if LocalSocketStream::connect(ours.clone()).is_ok() {
        return false;
    }
    if let Ok(listener) = ListenerOptions::new().name(ours).try_overwrite(true).create_sync() {
        std::thread::spawn(move || {
            for connection in listener.incoming() {
                let Ok(connection) = connection else { continue };
                let send = send.clone();
                // On a thread of its own, as the other side may take its time.
                std::thread::spawn(move || answer(&connection, &send));
            }
        });
    }
    true
}

/// A bare connection asks for the window. `play NAME` asks for that program's
/// profile, and is answered when the switch is over.
fn answer(connection: &LocalSocketStream, send: &UnboundedSender<Outside>) {
    let mut line = String::new();
    let _ = BufReader::new(connection.take(1024)).read_line(&mut line);
    let Some(program) = line.trim().strip_prefix("play ") else {
        let _ = send.unbounded_send(Outside::Open);
        return;
    };
    let (done, mut finished) = oneshot::channel();
    if send.unbounded_send(Outside::Play(program.to_owned(), done)).is_ok() {
        // It is dropped, not sent, when the switch is over.
        while let Ok(None) = finished.try_recv() {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let mut connection = connection;
    let _ = connection.write_all(b"ok\n");
}

/// Has the running app switch to a program's profile, and waits for it.
pub fn ask_to_play(program: &str, patience: Duration) -> Result<()> {
    let stream = LocalSocketStream::connect(name()?).context("tvlink is not running")?;
    let line = format!("play {program}\n");
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = (&stream).write_all(line.as_bytes()).and_then(|()| (&stream).read(&mut [0; 8]));
        let _ = send.send(result);
    });
    let read = receive.recv_timeout(patience).context("tvlink took too long")??;
    ensure!(read > 0, "tvlink did not answer");
    Ok(())
}
