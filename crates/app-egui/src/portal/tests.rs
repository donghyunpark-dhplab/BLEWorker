//! Portal client tests against a PRIVATE bus: a `dbus-daemon` started by the test (own config,
//! no service activation, empty environment) and a fake `org.freedesktop.portal.Desktop`
//! served with zbus. The desktop session bus is never touched (a real portal would pop up a
//! dialog). Skipped (with a note) when `dbus-daemon` is not installed.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

use tokio::sync::mpsc;
use zbus::conn::Builder;
use zbus::message::Type as MsgType;

use super::*;

/// A private `dbus-daemon`; killed on drop.
struct PrivateBus {
    child: Child,
    dir: PathBuf,
    address: String,
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn private_bus(name: &str) -> Option<PrivateBus> {
    let dir = std::env::temp_dir().join(format!("app-egui-portal-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let config = dir.join("bus.conf");
    // No <servicedir>/<standard_session_servicedirs/>: nothing can be auto-started on this bus
    // (in particular not the real xdg-desktop-portal).
    std::fs::write(
        &config,
        format!(
            r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:path={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
            dir.join("bus").display()
        ),
    )
    .expect("bus config");
    let child = Command::new("dbus-daemon")
        .env_clear()
        .arg(format!("--config-file={}", config.display()))
        .arg("--nofork")
        .arg("--print-address")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            eprintln!("dbus-daemon not available ({e}); portal test skipped");
            let _ = std::fs::remove_dir_all(&dir);
            return None;
        }
    };
    let mut line = String::new();
    let stdout = child.stdout.take().expect("piped stdout");
    BufReader::new(stdout)
        .read_line(&mut line)
        .expect("bus address");
    let address = line.trim().to_owned();
    assert!(address.starts_with("unix:"), "address: {address:?}");
    Some(PrivateBus {
        child,
        dir,
        address,
    })
}

async fn connect(address: &str) -> Connection {
    Builder::address(address)
        .build()
        .await
        .expect("connect to the private bus")
}

/// How the fake portal answers.
#[derive(Clone, Copy)]
enum Answer {
    Pick,
    Cancel,
    /// Ignores `handle_token` (portals < 0.9): answers on a path of its own.
    PickOwnPath,
}

/// Fails the test instead of hanging when a response never arrives.
async fn within<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(10), f)
        .await
        .expect("portal call timed out")
}

/// What the fake portal saw: method name, title, options.
type Seen = (String, String, HashMap<String, OwnedVariant>);

/// Serves `SaveFile` / `OpenDirectory` on `conn` until the test ends.
async fn fake_portal(address: &str, answer: Answer) -> (Connection, mpsc::UnboundedReceiver<Seen>) {
    let server = connect(address).await;
    server
        .request_name(DESKTOP_NAME)
        .await
        .expect("own the portal name");
    let (tx, rx) = mpsc::unbounded_channel();
    let conn = server.clone();
    tokio::spawn(async move {
        let mut stream = Box::pin(MessageStream::from(&conn));
        let mut own = 0;
        while let Some(Ok(msg)) = next(&mut stream).await {
            let h = msg.header();
            if msg.message_type() != MsgType::MethodCall
                || h.path().map(|p| p.as_str()) != Some(DESKTOP_PATH)
            {
                continue;
            }
            let member = h
                .member()
                .map(|m| m.as_str().to_owned())
                .unwrap_or_default();
            let sender = h
                .sender()
                .map(|s| s.as_str().to_owned())
                .unwrap_or_default();
            let (title, options) = match member.as_str() {
                "SaveFile" | "OpenFile" => {
                    let (_parent, title, options): (String, String, HashMap<String, OwnedVariant>) =
                        msg.body().deserialize().expect("SaveFile / OpenFile args");
                    (title, options)
                }
                "OpenDirectory" => {
                    let (_parent, fd, options): (
                        String,
                        zbus::OwnedFd,
                        HashMap<String, OwnedVariant>,
                    ) = msg.body().deserialize().expect("OpenDirectory args");
                    drop(fd);
                    (String::new(), options)
                }
                _ => continue,
            };
            let token = options
                .get("handle_token")
                .and_then(|v| match &**v {
                    Variant::Str(s) => Some(s.as_str().to_owned()),
                    _ => None,
                })
                .unwrap_or_default();
            let handle = match answer {
                Answer::PickOwnPath => {
                    own += 1;
                    format!("{DESKTOP_PATH}/request/legacy/{own}")
                }
                _ => request_path(&sender, &token),
            };
            let handle_path = OwnedObjectPath::try_from(handle.clone()).expect("path");
            conn.reply(&h, &(handle_path,)).await.expect("reply");
            if matches!(answer, Answer::PickOwnPath) {
                // A legacy portal's path is only known from the reply: the client subscribes
                // after it, so answer a moment later (a real dialog waits for the user anyway).
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            }
            let mut results: HashMap<&str, Variant<'_>> = HashMap::new();
            let code: u32 = match answer {
                Answer::Cancel => 1,
                Answer::Pick | Answer::PickOwnPath => {
                    if member == "SaveFile" || member == "OpenFile" {
                        results.insert(
                            "uris",
                            Variant::from(vec!["file:///tmp/picked%20dir/log%2B1.csv"]),
                        );
                    }
                    0
                }
            };
            conn.emit_signal(
                Some(sender.as_str()),
                handle.as_str(),
                REQUEST_IFACE,
                "Response",
                &(code, results),
            )
            .await
            .expect("Response signal");
            let _ = tx.send((member, title, options));
        }
    });
    (server, rx)
}

fn opts() -> SaveFileOptions {
    SaveFileOptions {
        title: "Export".to_owned(),
        current_name: "bleworker-log-20260102-030405.csv".to_owned(),
        current_folder: Some(PathBuf::from("/tmp/start")),
        filters: vec![("CSV".to_owned(), vec!["*.csv".to_owned()])],
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn save_file_round_trip_on_a_private_bus() {
    let Some(bus) = private_bus("save") else {
        return;
    };
    let (_server, mut seen) = fake_portal(&bus.address, Answer::Pick).await;
    let client = connect(&bus.address).await;
    let picked = within(save_file(&client, &opts())).await;
    assert_eq!(picked, Ok(Some(PathBuf::from("/tmp/picked dir/log+1.csv"))));
    let (member, title, options) = within(seen.recv()).await.expect("call seen");
    assert_eq!(member, "SaveFile");
    assert_eq!(title, "Export");
    let get = |k: &str| {
        options.get(k).map(|v| {
            let mut v: &Variant<'_> = v;
            while let Variant::Variant(inner) = v {
                v = inner;
            }
            v.clone()
        })
    };
    assert_eq!(
        get("current_name"),
        Some(Variant::from("bleworker-log-20260102-030405.csv"))
    );
    assert_eq!(get("modal"), Some(Variant::from(true)));
    match get("current_folder") {
        Some(Variant::Array(a)) => {
            let bytes: Vec<u8> = a
                .inner()
                .iter()
                .map(|b| match b {
                    Variant::U8(x) => *x,
                    _ => panic!("not ay"),
                })
                .collect();
            assert_eq!(bytes, b"/tmp/start\0");
        }
        other => panic!("current_folder: {other:?}"),
    }
    let filters = get("filters").expect("filters");
    assert_eq!(filters.value_signature().to_string(), "a(sa(us))");
    assert_eq!(
        get("current_filter").map(|v| v.value_signature().to_string()),
        Some("(sa(us))".to_owned())
    );
}

fn open_opts() -> OpenFileOptions {
    OpenFileOptions {
        title: "Import".to_owned(),
        current_folder: Some(PathBuf::from("/tmp/start")),
        filters: vec![("JSON".to_owned(), vec!["*.json".to_owned()])],
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn open_file_round_trip_and_cancel_on_a_private_bus() {
    let Some(bus) = private_bus("open") else {
        return;
    };
    {
        let (_server, mut seen) = fake_portal(&bus.address, Answer::Pick).await;
        let client = connect(&bus.address).await;
        let picked = within(open_file(&client, &open_opts())).await;
        assert_eq!(picked, Ok(Some(PathBuf::from("/tmp/picked dir/log+1.csv"))));
        let (member, title, options) = within(seen.recv()).await.expect("call seen");
        assert_eq!(member, "OpenFile");
        assert_eq!(title, "Import");
        let get = |k: &str| {
            options.get(k).map(|v| {
                let mut v: &Variant<'_> = v;
                while let Variant::Variant(inner) = v {
                    v = inner;
                }
                v.clone()
            })
        };
        assert_eq!(get("modal"), Some(Variant::from(true)));
        assert_eq!(get("multiple"), Some(Variant::from(false)), "a single file");
        assert!(
            get("current_name").is_none(),
            "OpenFile has no suggested name"
        );
        assert_eq!(
            get("filters").map(|v| v.value_signature().to_string()),
            Some("a(sa(us))".to_owned())
        );
        assert!(get("current_folder").is_some());
    }
    let bus2 = private_bus("open-cancel").expect("dbus-daemon was there a moment ago");
    let (_server, _seen) = fake_portal(&bus2.address, Answer::Cancel).await;
    let client = connect(&bus2.address).await;
    assert_eq!(within(open_file(&client, &open_opts())).await, Ok(None));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn open_file_without_a_portal_is_unavailable() {
    let Some(bus) = private_bus("open-none") else {
        return;
    };
    let client = connect(&bus.address).await;
    match within(open_file(&client, &open_opts())).await {
        Err(PortalError::Unavailable(m)) => assert!(m.contains("ServiceUnknown"), "{m}"),
        other => panic!("expected Unavailable, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_legacy_paths_and_open_directory() {
    let Some(bus) = private_bus("cancel") else {
        return;
    };
    {
        let (server, _seen) = fake_portal(&bus.address, Answer::Cancel).await;
        let client = connect(&bus.address).await;
        assert_eq!(
            within(save_file(&client, &opts())).await,
            Ok(None),
            "cancelled"
        );
        drop(server);
    }
    let bus2 = private_bus("legacy").expect("dbus-daemon was there a moment ago");
    let (_server, mut seen) = fake_portal(&bus2.address, Answer::PickOwnPath).await;
    let client = connect(&bus2.address).await;
    assert_eq!(
        within(save_file(&client, &opts())).await,
        Ok(Some(PathBuf::from("/tmp/picked dir/log+1.csv"))),
        "response on the portal's own request path"
    );
    let _ = within(seen.recv()).await;
    let dir = std::env::temp_dir();
    assert_eq!(within(open_directory(&client, &dir)).await, Ok(()));
    let (member, _, options) = within(seen.recv()).await.expect("call seen");
    assert_eq!(member, "OpenDirectory");
    assert!(options.contains_key("handle_token"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_portal_is_unavailable() {
    let Some(bus) = private_bus("none") else {
        return;
    };
    let client = connect(&bus.address).await;
    match within(save_file(&client, &opts())).await {
        Err(PortalError::Unavailable(m)) => assert!(m.contains("ServiceUnknown"), "{m}"),
        other => panic!("expected Unavailable, got {other:?}"),
    }
}

#[test]
fn request_paths_and_file_uris() {
    assert_eq!(
        request_path(":1.42", "tok_1"),
        "/org/freedesktop/portal/desktop/request/1_42/tok_1"
    );
    assert_eq!(
        file_uri_to_path("file:///home/me/a%20b.csv"),
        Some(PathBuf::from("/home/me/a b.csv"))
    );
    assert_eq!(
        file_uri_to_path("file://localhost/x/%ED%95%9C.txt"),
        Some(PathBuf::from("/x/한.txt"))
    );
    assert_eq!(file_uri_to_path("file://host/x"), None);
    assert_eq!(file_uri_to_path("https://x/y"), None);
    assert_eq!(file_uri_to_path("file:///bad%2"), None);
    assert!(next_token() != next_token());
}
