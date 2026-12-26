//! `frontend::update` against a fake release on 127.0.0.1 (no network): when it asks, what it
//! says, and what a download leaves in the folder.

#[path = "../../cli/tests/support/fake_release.rs"]
mod fake_release;

use cli::release::{hex, sha256};
use fake_release::{json, server, Reply, Server};
use frontend::update::{Config, Notice, Report, Updater, Version, LATEST_URL};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const RUNNING: Version = Version(0, 3, 100);
const ZIP: &str = "emu-xy-0.3.200-macos-arm64.zip";
const SUMS: &str = "SHA256SUMS.txt";
const DAY: u64 = 24 * 3600;

/// A folder of the test's own, with the per-user folder's file and a Downloads folder.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("emu-xy-update-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("downloads")).unwrap();
        Dir(d)
    }

    fn store(&self) -> PathBuf {
        self.0.join("config/update.txt")
    }

    fn downloads(&self) -> PathBuf {
        self.0.join("downloads")
    }

    fn config(&self, api: &str) -> Config {
        Config {
            api: Some(api.into()),
            store: Some(self.store()),
            downloads: Some(self.downloads()),
            package: Some("macos-arm64"),
            running: Some(RUNNING),
            first_look: Duration::ZERO,
        }
    }

    /// The names in the Downloads folder, sorted.
    fn files(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.downloads())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        v.sort();
        v
    }

    /// The time of the next check in the file, from now, in seconds.
    fn next_check(&self) -> i64 {
        let t = std::fs::read_to_string(self.store()).unwrap();
        let v = t.lines().find_map(|l| l.strip_prefix("next_check = "));
        v.unwrap().parse::<i64>().unwrap() - now() as i64
    }

    fn set_store(&self, text: &str) {
        std::fs::create_dir_all(self.store().parent().unwrap()).unwrap();
        std::fs::write(self.store(), text).unwrap();
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn now() -> u64 {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    t.unwrap().as_secs()
}

fn wait(what: &str, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(20), "waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A moment in which a check that should not happen would have.
fn a_moment() {
    std::thread::sleep(Duration::from_millis(200));
}

/// The package of the fake release: a few pieces long.
fn zip() -> Vec<u8> {
    (0..100_000u32).map(|i| ((i * 31) >> 3) as u8).collect()
}

fn sums(name: &str, of: &[u8]) -> String {
    let other = "0".repeat(64);
    format!(
        "{}  {name}\n{other}  emu-xy-0.3.200-windows-x86_64.zip\n",
        hex(&sha256(of))
    )
}

/// The release 0.3.200 with `files`, each served at its name.
fn release(files: Vec<(&'static str, Reply)>) -> Server {
    server(|base| {
        let listed: Vec<_> = files
            .iter()
            .map(|(n, r)| (*n, format!("{base}/files/{n}"), r.body.len()))
            .collect();
        let j = json("v0.3.200", "https://example.com/not-ours", &listed);
        let mut routes = vec![("/latest".to_string(), Reply::ok(j))];
        routes.extend(
            files
                .iter()
                .map(|(n, r)| (format!("/files/{n}"), r.clone())),
        );
        routes
    })
}

/// A good release.
fn good() -> Server {
    release(vec![
        (ZIP, Reply::ok(zip())),
        (SUMS, Reply::ok(sums(ZIP, &zip()))),
    ])
}

fn latest(s: &Server) -> String {
    format!("{}/latest", s.base)
}

/// The release's API answer alone.
fn api(body: String) -> Server {
    server(|_| vec![("/latest".into(), Reply::ok(body))])
}

fn ask(u: &Updater) -> Report {
    u.check_now();
    wait("the check", || u.report() != Report::Asking);
    u.report()
}

fn download(u: &Updater) -> Notice {
    u.download();
    wait("the download", || {
        !matches!(u.notice(), Notice::Downloading { .. })
    });
    u.notice()
}

fn failed(n: Notice) -> String {
    match n {
        Notice::Failed { why, .. } => why,
        n => panic!("{n:?}"),
    }
}

#[test]
fn it_asks_once_a_day_and_says_a_newer_release() {
    let d = Dir::new("day");
    let s = good();
    let mut u = Updater::new(d.config(&latest(&s)));
    assert_eq!(u.notice(), Notice::None);
    u.tick(true);
    wait("the notice", || u.notice() != Notice::None);
    let Notice::Found(f) = u.notice() else {
        panic!("{:?}", u.notice());
    };
    assert_eq!(f.version, Version(0, 3, 200));
    assert!(f.can_download());
    assert_eq!(u.report(), Report::Newer(f.version));
    assert!((DAY as i64 - 60..=DAY as i64).contains(&d.next_check()));
    // the page is made from the version, whatever the release says
    assert_eq!(
        f.version.page(),
        "https://github.com/bagofwaffles/emu-xy/releases/tag/v0.3.200"
    );
    // a request says nothing of the user or the computer
    let head = s.requests.lock().unwrap()[0].to_lowercase();
    let names: Vec<&str> = head
        .lines()
        .skip(1)
        .filter_map(|l| l.split(':').next())
        .filter(|n| !n.is_empty())
        .collect();
    assert!(head.contains("user-agent: emu-xy\r\n"), "{head}");
    for n in names {
        assert!(
            [
                "host",
                "accept",
                "accept-encoding",
                "user-agent",
                "connection"
            ]
            .contains(&n),
            "{head}"
        );
    }
    // the same day: this window, and the next one
    u.tick(true);
    let mut again = Updater::new(d.config(&latest(&s)));
    again.tick(true);
    a_moment();
    assert_eq!(s.asked("/latest"), 1);
    assert_eq!(again.notice(), Notice::None);
    // the day after
    d.set_store(&format!("next_check = {}\n", now() - 1));
    let mut u = Updater::new(d.config(&latest(&s)));
    u.tick(true);
    wait("the notice", || u.notice() != Notice::None);
    assert_eq!(s.asked("/latest"), 2);
    // a clock that was far ahead does not end the checks
    d.set_store(&format!("next_check = {}\n", now() + 30 * DAY));
    let mut u = Updater::new(d.config(&latest(&s)));
    u.tick(true);
    wait("the notice", || u.notice() != Notice::None);
}

#[test]
fn it_does_not_ask_before_its_time_when_off_or_when_it_cannot_tell() {
    let s = good();
    let d = Dir::new("quiet");
    let mut late = d.config(&latest(&s));
    late.first_look = Duration::from_secs(60);
    let mut u = Updater::new(late);
    assert!(u.tick(true).unwrap() > Duration::from_secs(50));
    // the setting is off: not until it is on
    let mut off = Updater::new(d.config(&latest(&s)));
    assert_eq!(off.tick(false), None);
    // a build that does not know its version; nowhere to keep the time of the check; a file
    // that cannot be written; a scripted run
    let mut unknown = d.config(&latest(&s));
    unknown.running = None;
    let mut unknown = Updater::new(unknown);
    assert_eq!(unknown.tick(true), None);
    let mut nowhere = d.config(&latest(&s));
    nowhere.store = None;
    assert_eq!(Updater::new(nowhere).tick(true), None);
    let mut blocked = d.config(&latest(&s));
    std::fs::write(d.0.join("file"), "").unwrap();
    blocked.store = Some(d.0.join("file/update.txt"));
    let mut blocked = Updater::new(blocked);
    blocked.tick(true);
    let mut scripted = d.config(&latest(&s));
    scripted.api = None;
    let mut scripted = Updater::new(scripted);
    assert_eq!(scripted.tick(true), None);
    a_moment();
    assert_eq!(s.asked("/latest"), 0);
    assert!(matches!(ask(&scripted), Report::Failed(_)));
    assert_eq!(s.asked("/latest"), 0);
    // but the user may ask, also with the setting off
    assert_eq!(ask(&unknown), Report::Unknown(Version(0, 3, 200)));
    assert_eq!(unknown.notice(), Notice::None, "not known to be newer");
    assert_eq!(ask(&off), Report::Newer(Version(0, 3, 200)));
    d.set_store("");
    off.tick(true);
    wait("the check", || s.asked("/latest") == 3);
}

#[test]
fn no_newer_release_shows_no_notice() {
    for tag in ["v0.3.100", "v0.3.99", "v0.2.900"] {
        let d = Dir::new("same");
        let s = api(json(tag, "", &[]));
        let u = Updater::new(d.config(&latest(&s)));
        let v = Version::of_tag(tag).unwrap();
        assert_eq!(ask(&u), Report::UpToDate(v));
        assert_eq!(u.notice(), Notice::None);
    }
}

#[test]
fn a_skipped_version_is_not_said_again_but_a_newer_one_is() {
    let d = Dir::new("skip");
    let s = good();
    let u = Updater::new(d.config(&latest(&s)));
    ask(&u);
    u.skip().unwrap();
    assert_eq!(u.notice(), Notice::None);
    let tomorrow = |v: &str| d.set_store(&format!("next_check = 0\nskipped = {v}\n"));
    let text = std::fs::read_to_string(d.store()).unwrap();
    assert!(text.contains("\nskipped = 0.3.200\n"), "{text}");
    tomorrow("0.3.200");
    let mut u = Updater::new(d.config(&latest(&s)));
    u.tick(true);
    wait("the check", || u.report() != Report::None);
    assert_eq!(u.report(), Report::Newer(Version(0, 3, 200)));
    assert_eq!(u.notice(), Notice::None);
    // asked for, it is shown all the same
    ask(&u);
    assert!(matches!(u.notice(), Notice::Found(_)));
    // close: until the next check
    u.close();
    assert_eq!(u.notice(), Notice::None);
    tomorrow("0.3.199");
    let mut u = Updater::new(d.config(&latest(&s)));
    u.tick(true);
    wait("the notice", || matches!(u.notice(), Notice::Found(_)));
}

#[test]
fn without_a_network_it_is_silent_and_tries_again_in_an_hour() {
    let d = Dir::new("offline");
    // a port nobody listens on
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let mut u = Updater::new(d.config(&format!("http://127.0.0.1:{port}/latest")));
    u.tick(true);
    wait("the attempt", || {
        d.store().exists() && d.next_check() <= 3600
    });
    assert!(d.next_check() > 3500);
    assert_eq!((u.report(), u.notice()), (Report::None, Notice::None));
    // asked for, it says why
    let Report::Failed(e) = ask(&u) else {
        panic!("{:?}", u.report());
    };
    assert!(e.contains("127.0.0.1"), "{e}");
    assert_eq!(u.notice(), Notice::None);
}

#[test]
fn an_answer_that_is_no_release_is_an_error_and_no_notice() {
    let release = |more: &str| format!("{{\"tag_name\": \"v9.0.0\", {more}, \"assets\": []}}");
    let mut answers = vec![
        Reply::ok(""),
        Reply::ok("<html>log in to the hotel's network</html>"),
        Reply::ok("{\"tag_name\": "),
        Reply::ok("[]"),
        Reply::ok("{\"tag_name\": 7}"),
        Reply::ok("\"\\u12"),
        Reply::ok("[".repeat(200_000)),
        Reply::ok(vec![0xff, 0xfe, 0]),
        Reply::ok(vec![b' '; 3 << 20]),
        Reply::ok(release("\"draft\": true")),
        Reply::ok(release("\"prerelease\": true")),
        Reply::status("403 Forbidden"),
        Reply::status("500 Internal Server Error"),
        Reply::redirect("https://example.com/latest"),
        Reply::redirect("/latest"),
        Reply::redirect(""),
    ];
    // tags that are not a version
    for tag in [
        "",
        "v",
        "9.0.0",
        "V9.0.0",
        "v9.0",
        "v9.0.0.0",
        "v9.0.0-rc1",
        "v9.0.0 ",
        "v09.0.0",
        "v9.0.99999999999999999999",
        "v-1.0.0",
        "v+9.0.0",
        "v9.0.0/../../../evil",
        "v../../evil",
        "v９.0.0",
        "latest",
    ] {
        answers.push(Reply::ok(json(tag, "", &[])));
    }
    answers.push(Reply::ok(json(&"v9".repeat(10_000), "", &[])));
    for r in answers {
        let what = String::from_utf8_lossy(&r.body[..r.body.len().min(60)]).to_string();
        let d = Dir::new("bad");
        let s = server(|_| vec![("/latest".into(), r)]);
        let u = Updater::new(d.config(&latest(&s)));
        let Report::Failed(e) = ask(&u) else {
            panic!("{what}: {:?}", u.report());
        };
        assert!(e.len() < 500 && e.is_ascii(), "{what}: {e}");
        assert_eq!(u.notice(), Notice::None, "{what}");
        assert!(d.next_check() > 3601, "{what}: it was asked today");
        // the same in an automatic check: nothing is said
        d.set_store("");
        let mut u = Updater::new(d.config(&latest(&s)));
        let before = s.asked("/latest");
        u.tick(true);
        wait("the check", || s.asked("/latest") > before);
        a_moment();
        assert_eq!((u.report(), u.notice()), (Report::None, Notice::None));
    }
}

#[test]
fn the_package_is_downloaded_checked_and_found_again() {
    let d = Dir::new("download");
    // through a redirect, as GitHub's
    let s = server(|base| {
        let files = [
            (ZIP, format!("{base}/a"), zip().len()),
            (SUMS, format!("{base}/sums"), 1),
        ];
        vec![
            ("/latest".into(), Reply::ok(json("v0.3.200", "", &files))),
            ("/a".into(), Reply::redirect(format!("{base}/b"))),
            ("/b".into(), Reply::redirect("/c?signed=1")),
            ("/c?signed=1".into(), Reply::ok(zip())),
            ("/sums".into(), Reply::ok(sums(ZIP, &zip()))),
        ]
    });
    let u = Updater::new(d.config(&latest(&s)));
    ask(&u);
    let Notice::Ready { file, had, .. } = download(&u) else {
        panic!("{:?}", u.notice());
    };
    assert!(!had);
    assert_eq!(file, d.downloads().join(ZIP));
    assert_eq!(std::fs::read(&file).unwrap(), zip());
    assert_eq!(d.files(), [ZIP]);
    // the notice stays through a check, until it is closed
    ask(&u);
    assert!(matches!(u.notice(), Notice::Ready { .. }));
    u.close();
    // again: the file that is there
    ask(&u);
    let Notice::Ready { file: f, had, .. } = download(&u) else {
        panic!("{:?}", u.notice());
    };
    assert!(had);
    assert_eq!(f, file);
    assert_eq!(s.asked("/a"), 1);
    assert_eq!(d.files(), [ZIP]);
}

#[test]
fn another_file_of_that_name_is_left_alone() {
    let d = Dir::new("collision");
    let s = good();
    let second = "emu-xy-0.3.200-macos-arm64 (2).zip";
    let third = "emu-xy-0.3.200-macos-arm64 (3).zip";
    std::fs::write(d.downloads().join(ZIP), "mine").unwrap();
    std::fs::create_dir(d.downloads().join(second)).unwrap();
    std::fs::write(d.downloads().join(format!("{ZIP}.part")), "also mine").unwrap();
    let u = Updater::new(d.config(&latest(&s)));
    ask(&u);
    let Notice::Ready { file, had, .. } = download(&u) else {
        panic!("{:?}", u.notice());
    };
    assert!(!had);
    assert_eq!(file, d.downloads().join(third));
    let read = |n: &str| std::fs::read(d.downloads().join(n)).unwrap();
    assert_eq!(read(ZIP), b"mine");
    assert_eq!(read(&format!("{ZIP}.part")), b"also mine");
    assert_eq!(read(third), zip());
    assert_eq!(d.files().len(), 4);
    // and the good one is found behind the others
    u.close();
    ask(&u);
    let n = download(&u);
    assert!(matches!(n, Notice::Ready { had: true, .. }), "{n:?}");
    assert_eq!(d.files().len(), 4);
}

#[test]
fn a_download_that_cannot_be_checked_leaves_nothing() {
    let zeros = "0".repeat(64);
    let sums_of = |r: Reply| vec![(ZIP, Reply::ok(zip())), (SUMS, r)];
    let mut short = Reply::ok(zip());
    short.body.truncate(50_000);
    let cases: Vec<(Vec<(&'static str, Reply)>, &str)> = vec![
        // a wrong hash; no sums file; one that does not name the package, has half a hash, is
        // too long, is not there
        (sums_of(Reply::ok(sums(ZIP, b"other"))), "SHA-256"),
        (vec![(ZIP, Reply::ok(zip()))], SUMS),
        (sums_of(Reply::ok(sums("other.zip", &zip()))), "lists no"),
        (
            sums_of(Reply::ok(format!("{}  {ZIP}\n", &zeros[..40]))),
            "lists no",
        ),
        (sums_of(Reply::ok(vec![b'0'; 100_000])), "more than"),
        (sums_of(Reply::status("404 Not Found")), "404"),
        // a package cut short, one that is not there, one somewhere else
        (
            vec![(ZIP, short), (SUMS, Reply::ok(sums(ZIP, &zip())))],
            "SHA-256",
        ),
        (
            vec![
                (ZIP, Reply::status("404 Not Found")),
                (SUMS, Reply::ok(sums(ZIP, &zip()))),
            ],
            "404",
        ),
        (
            vec![
                (ZIP, Reply::redirect("http://127.0.0.1:1/x.zip")),
                (SUMS, Reply::ok(sums(ZIP, &zip()))),
            ],
            "not an address",
        ),
    ];
    for (files, says) in cases {
        let d = Dir::new("unchecked");
        let s = release(files);
        let u = Updater::new(d.config(&latest(&s)));
        ask(&u);
        let why = failed(download(&u));
        assert!(why.contains(says), "{says}: {why}");
        assert_eq!(d.files(), Vec::<String>::new(), "{says}");
        // it can be tried again
        assert!(failed(download(&u)).contains(says));
    }
}

/// The size the release gives is the most that is taken.
#[test]
fn a_package_longer_than_the_release_says_is_refused() {
    let d = Dir::new("long");
    let s = server(|base| {
        let files = [
            (ZIP, format!("{base}/zip"), 10_000),
            (SUMS, format!("{base}/sums"), 1),
        ];
        vec![
            ("/latest".into(), Reply::ok(json("v0.3.200", "", &files))),
            ("/zip".into(), Reply::ok(zip())),
            ("/sums".into(), Reply::ok(sums(ZIP, &zip()))),
        ]
    });
    let u = Updater::new(d.config(&latest(&s)));
    ask(&u);
    assert!(failed(download(&u)).contains("more than 10000 bytes"));
    assert!(d.files().is_empty());
}

#[test]
fn hostile_names_and_addresses_are_not_used() {
    // no file with exactly the name made here: only the release's page is offered
    for name in [
        "../emu-xy-0.3.200-macos-arm64.zip",
        "emu-xy-0.3.200-macos-arm64.zip/../../x",
        "/tmp/emu-xy-0.3.200-macos-arm64.zip",
        "emu-xy-0.3.201-macos-arm64.zip",
        "emu-xy-0.3.200-macos-arm64.app",
        "",
    ] {
        let d = Dir::new("names");
        let s = server(|base| {
            let files = [(name, format!("{base}/zip"), 5)];
            vec![("/latest".into(), Reply::ok(json("v0.3.200", "", &files)))]
        });
        let u = Updater::new(d.config(&latest(&s)));
        ask(&u);
        let Notice::Found(f) = u.notice() else {
            panic!("{name}: {:?}", u.notice());
        };
        assert!(!f.can_download(), "{name}");
        u.download();
        assert!(matches!(u.notice(), Notice::Found(_)));
    }
    // the right name at a wrong address
    for url in [
        "https://example.com/x.zip",
        "http://github.com/x.zip",
        "https://github.com@elsewhere/x.zip",
        "file:///etc/hosts",
        "x.zip",
        "",
    ] {
        let d = Dir::new("addresses");
        let s = server(|base| {
            let files = [(ZIP, url.to_string(), 5), (SUMS, format!("{base}/sums"), 1)];
            vec![
                ("/latest".into(), Reply::ok(json("v0.3.200", "", &files))),
                ("/sums".into(), Reply::ok(sums(ZIP, &zip()))),
            ]
        });
        let u = Updater::new(d.config(&latest(&s)));
        ask(&u);
        let why = failed(download(&u));
        assert!(why.contains("not an address"), "{url}: {why}");
        assert!(d.files().is_empty(), "{url}");
    }
}

/// A release whose package takes a few seconds.
fn slow() -> Server {
    let mut z = Reply::ok(zip());
    z.pace = Duration::from_millis(400);
    release(vec![(ZIP, z), (SUMS, Reply::ok(sums(ZIP, &zip())))])
}

fn part_way(u: &Updater, d: &Dir) {
    u.download();
    wait("a part of it", || {
        matches!(u.notice(), Notice::Downloading { got, total, .. }
            if got > 0 && total == Some(100_000))
    });
    assert_eq!(d.files(), [format!("{ZIP}.part")], "a temporary name");
}

#[test]
fn a_cancelled_download_leaves_nothing_and_can_be_started_again() {
    let d = Dir::new("cancel");
    let s = slow();
    let u = Updater::new(d.config(&latest(&s)));
    ask(&u);
    part_way(&u, &d);
    // a check meanwhile does not take the notice away, nor does close
    ask(&u);
    u.close();
    assert!(matches!(u.notice(), Notice::Downloading { .. }));
    u.cancel();
    assert!(matches!(u.notice(), Notice::Found(_)));
    assert!(d.files().is_empty());
    // the end of the stopped one says nothing of the new one
    let n = download(&u);
    assert!(matches!(n, Notice::Ready { had: false, .. }), "{n:?}");
    assert_eq!(d.files(), [ZIP]);
}

#[test]
fn a_window_that_closes_leaves_no_part_of_a_download() {
    let d = Dir::new("drop");
    let s = slow();
    let u = Updater::new(d.config(&latest(&s)));
    ask(&u);
    part_way(&u, &d);
    drop(u);
    assert!(d.files().is_empty());
    a_moment();
    a_moment();
    a_moment();
    assert!(d.files().is_empty());
}

#[test]
fn versions_compare_as_numbers() {
    let v = |t| Version::parse(t).unwrap();
    assert!(v("0.3.200") > v("0.3.99"));
    assert!(v("0.10.0") > v("0.9.999"));
    assert!(v("1.0.0") > v("0.999.999"));
    assert_eq!(v("0.3.194"), Version(0, 3, 194));
    assert_eq!(v("0.3.194").to_string(), "0.3.194");
    assert_eq!(Version::of_tag("v0.3.194"), Some(Version(0, 3, 194)));
}

#[test]
fn the_environment_says_who_is_asked_and_where_files_go() {
    let config = |pairs: &[(&str, &str)], scripted| {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Config::from_env(
            &move |k| {
                let p = pairs.iter().find(|(n, _)| n == k);
                p.map(|(_, v)| v.into())
            },
            scripted,
        )
    };
    let url = |u: &str| config(&[("EMU_XY_UPDATE_URL", u)], true).api;
    assert_eq!(config(&[], false).api.as_deref(), Some(LATEST_URL));
    assert_eq!(config(&[], true).api, None, "a scripted run");
    for u in [
        "http://127.0.0.1:8000/latest",
        "http://localhost/latest",
        "http://[::1]:80/latest",
        "https://example.com/latest",
    ] {
        assert_eq!(url(u).as_deref(), Some(u));
    }
    for u in [
        "http://example.com/latest",
        "http://127.0.0.1.example.com/",
        "http://localhost@elsewhere/",
        "http://127.0.0.1:80@elsewhere/",
        "ftp://127.0.0.1/",
        "x",
    ] {
        assert_eq!(url(u), None, "{u}");
    }
    let c = config(
        &[("EMU_XY_CONFIG_DIR", "/c"), ("EMU_XY_DOWNLOADS_DIR", "/d")],
        true,
    );
    assert_eq!(c.store.as_deref(), Some(Path::new("/c/update.txt")));
    assert_eq!(c.downloads.as_deref(), Some(Path::new("/d")));
    let off = |v: &'static str| {
        frontend::update::off_in_env(&move |k| (k == "EMU_XY_NO_UPDATE_CHECK").then(|| v.into()))
    };
    assert!(off("1") && off("yes") && !off("0") && !off(""));
}
