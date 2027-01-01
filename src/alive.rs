//! Whether a folder of this machine answers.
//!
//! A share whose server is off does not say so: NFS, as it is mounted unless somebody asked otherwise, waits for the
//! server for as long as that takes, and whoever looks into the share waits with it, for days perhaps, and cannot be
//! stopped. On the threads that serve everything else two of them were enough, on a machine with two cores, to stop the
//! page and every other backup.
//!
//! So whoever is about to use a folder asks here first whether it answers, on a thread of its own and for so long at
//! most. A share that does not answer is asked once, whatever folder of it is meant, over a link too: whoever asks after
//! that waits for the same answer, for each question more would be one thread more that nobody can take back.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use crate::disks::Paths;
use crate::ground;
use crate::procs::lock;

/// The page's code for some folders that do not answer.
pub const SILENT: &str = "folder_silent";
/// How long an operation waits for a folder: a disk that sleeps takes some seconds to turn, and a server that is started
/// again some more.
pub const PATIENT: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 60_000 });
/// How long somebody at the page does, who asks for that folder.
pub const BRIEF: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 10_000 });
/// How long a page does that has many other things to say.
pub const GLANCE: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 2_000 });

/// A question that was asked: since when, and what says when there is an answer.
type Question = (Instant, watch::Receiver<bool>);
/// Those that have no answer yet, by what was asked (place_of).
static ASKED: LazyLock<Mutex<HashMap<String, Question>>> = LazyLock::new(Mutex::default);
/// Where the system tells what is mounted.
static SYSTEM: LazyLock<Paths> = LazyLock::new(Paths::system);

// ---------------------------
//   place_of
// ---------------------------
/// What is asked for a folder: of one on a share, where that is mounted. What is on it answers as it does, and one
/// thread waits for all of it.
fn place_of(paths: &Paths, folder: &str) -> String {
    let mountinfo = std::fs::read_to_string(&paths.mountinfo).unwrap_or_default();
    ground::share_at(&mountinfo, Path::new(folder)).unwrap_or_else(|| folder.to_string())
}

// ---------------------------
//   ask
// ---------------------------
/// Ask for a folder, unless its place was asked already and has not answered yet.
fn ask(folder: &str) -> Question {
    ask_on(&SYSTEM, folder)
}

/// The same, by what is mounted there (paths).
fn ask_on(paths: &Paths, folder: &str) -> Question {
    let place = place_of(paths, folder);
    let mut asked = lock(&ASKED);
    if let Some(found) = asked.get(&place) {
        return found.clone();
    }
    let (tell, answer) = watch::channel(false);
    let found = (Instant::now(), answer);
    asked.insert(place.clone(), found.clone());
    let paths = paths.clone();
    tokio::spawn(async move {
        let (seen, own) = (paths.clone(), place.clone());
        let looks = tokio::task::spawn_blocking(move || {
            let share = ground::share_over(&seen, Path::new(&own));
            let led = share
                .map(|share| share.to_string_lossy().into_owned())
                .filter(|share| *share != own);
            if led.is_none() {
                look(&own);
            }
            led
        });
        // Over a link it is on a share: that is asked then, as for all that is on it.
        if let Ok(Some(share)) = looks.await {
            let _ = ask_on(&paths, &share).1.wait_for(|answered| *answered).await;
        }
        // First, so that whoever comes now asks anew.
        lock(&ASKED).remove(&place);
        let _ = tell.send(true);
    });
    found
}

// ---------------------------
//   answers
// ---------------------------
/// Whether a folder answers within so long. One that is not there does, as any other thing that it may be: what counts is
/// that somebody says it.
pub async fn answers(folder: &str, within: Duration) -> bool {
    heard(ask(folder).1, within).await
}

/// The same, where one that has been silent for as long already is not waited for again (silent_still).
pub async fn answers_still(folder: &str, within: Duration) -> bool {
    let (since, answer) = ask(folder);
    heard(answer, within.saturating_sub(since.elapsed())).await
}

/// Whether an answer comes within so long.
async fn heard(mut answer: watch::Receiver<bool>, within: Duration) -> bool {
    let answered = answer.wait_for(|answered| *answered);
    // An end without an answer is one too: there is nobody to wait for.
    tokio::time::timeout(within, answered).await.is_ok()
}

/// Look at a folder in a way that its server has to answer: how much room there is, which nothing keeps from before.
fn look(folder: &str) {
    #[cfg(test)]
    tests::wait_while_silent(folder);
    let _ = nix::sys::statvfs::statvfs(Path::new(folder));
}

// ---------------------------
//   silent
// ---------------------------
/// Those of some folders that do not answer within so long, all asked together.
pub async fn silent(folders: &[String], within: Duration) -> Vec<String> {
    not_heard(folders, |_| within).await
}

// ---------------------------
//   silent_still
// ---------------------------
/// The same, where one that has been silent for as long already is not waited for again: every look at the page would
/// take as long, for days perhaps, and so would each step of a backup.
pub async fn silent_still(folders: &[String], within: Duration) -> Vec<String> {
    not_heard(folders, |since: Instant| within.saturating_sub(since.elapsed())).await
}

/// Those of some folders that do not answer within what is left for each, by when it was asked.
async fn not_heard(folders: &[String], left: impl Fn(Instant) -> Duration) -> Vec<String> {
    let asked = folders.iter().map(|folder| {
        let (since, answer) = ask(folder);
        heard(answer, left(since))
    });
    let answered = futures_util::future::join_all(asked).await;
    let silent = folders.iter().zip(answered).filter(|(_, answered)| !answered);
    silent.map(|(folder, _)| folder.clone()).collect()
}

// ---------------------------
//   words
// ---------------------------
/// Of some folders that do not answer, for the log.
pub fn words(folders: &[String]) -> String {
    let verb = if folders.len() == 1 { "does" } else { "do" };
    format!(
        "{} {verb} not answer: a share whose server is off, perhaps",
        folders.join(", ")
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The folders that do not answer, for the tests.
    static SILENT: Mutex<Vec<String>> = Mutex::new(Vec::new());
    /// How many times each was looked at.
    static LOOKS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    /// What somebody looked into without asking first, each with the silent folder that it is on, or leads to: there the
    /// program would wait for ever.
    static STUCK: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

    /// A folder, with all that is in it, that does not answer until this is dropped; the test fails then if somebody
    /// looked into it (nobody_waits).
    pub(crate) struct Silence(String);

    impl Silence {
        /// As one on a share whose server is off.
        pub(crate) fn of(folder: &Path) -> Self {
            let folder = folder.to_string_lossy().into_owned();
            lock(&SILENT).push(folder.clone());
            Self(folder)
        }
    }

    impl Drop for Silence {
        fn drop(&mut self) {
            lock(&SILENT).retain(|folder| *folder != self.0);
            let stuck: Vec<(String, String)> = lock(&STUCK).extract_if(.., |(silent, _)| *silent == self.0).collect();
            assert!(
                stuck.is_empty() || std::thread::panicking(),
                "looked into, and nobody answers there: {stuck:?}"
            );
        }
    }

    /// How many times a folder was looked at.
    pub(crate) fn looks_at(folder: &Path) -> usize {
        let looks = lock(&LOOKS);
        looks.iter().filter(|looked| Path::new(looked) == folder).count()
    }

    /// The silent folder that one is on, with the links on its way followed.
    fn silent_one(folder: &Path) -> Option<String> {
        let real = folder.ancestors().find_map(|above| {
            let rest = folder.strip_prefix(above).ok()?;
            Some(std::fs::canonicalize(above).ok()?.join(rest))
        });
        let on = |silent: &String| folder.starts_with(silent) || real.as_ref().is_some_and(|real| real.starts_with(silent));
        lock(&SILENT).iter().find(|silent| on(silent)).cloned()
    }

    /// Of a look into a folder, where a link leads too: on a silent one it would never end.
    pub(crate) fn nobody_waits(path: &Path) {
        if let Some(silent) = silent_one(path) {
            lock(&STUCK).push((silent, path.to_string_lossy().into_owned()));
        }
    }

    /// Of a look at what is at a path, which may be a link itself.
    pub(crate) fn nobody_waits_at(path: &Path) {
        let is_link = std::fs::symlink_metadata(path).is_ok_and(|found| found.is_symlink());
        nobody_waits(if is_link { path.parent().unwrap_or(path) } else { path });
    }

    /// Stand still while a folder is silent, as the system does.
    pub(super) fn wait_while_silent(folder: &str) {
        lock(&LOOKS).push(folder.to_string());
        while silent_one(Path::new(folder)).is_some() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// One that answers does at once, also when it is not there; one that does not is given up after so long, and asked
    /// once, whoever asks for it.
    #[tokio::test]
    async fn a_folder_that_does_not_answer() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        let looks = |folder: &str| looks_at(Path::new(folder));
        for folder in [dir.path().to_string_lossy().into_owned(), at("not/there")] {
            assert!(answers(&folder, PATIENT).await, "{folder}");
        }
        let nas = at("nas");
        let silence = Silence::of(Path::new(&nas));
        let begun = Instant::now();
        let asked = [&nas, &nas, &nas].map(|folder| answers(folder, BRIEF));
        assert_eq!(futures_util::future::join_all(asked).await, [false; 3]);
        assert!(!answers(&nas, BRIEF).await);
        assert!(begun.elapsed() >= BRIEF * 2, "{:?}", begun.elapsed());
        assert_eq!(looks(&nas), 1, "one thread waits for it, and no more");
        // The others are not held up; and of some it says which, asked all together.
        assert!(answers(&at("other"), BRIEF).await);
        let some = [at("other"), nas.clone()];
        assert_eq!(silent(&some, BRIEF).await, std::slice::from_ref(&nas));
        assert!(silent(&some[..1], BRIEF).await.is_empty());
        let many: Vec<String> = (0..30).map(|n| at(&format!("nas/{n}"))).collect();
        let begun = Instant::now();
        assert_eq!(silent(&many, BRIEF).await, many);
        assert!(begun.elapsed() < BRIEF * 15, "{:?}", begun.elapsed());
        // One that has been silent for as long is not waited for again: told at once, by who asks so.
        let long = Duration::from_secs(1);
        assert!(!answers(&nas, long).await);
        let begun = Instant::now();
        assert_eq!(silent_still(&some, long).await, std::slice::from_ref(&nas));
        assert!(!answers_still(&nas, long).await && answers_still(&some[0], long).await);
        assert!(begun.elapsed() < long, "{:?}", begun.elapsed());
        let other = Silence::of(Path::new(&at("other")));
        assert_eq!(silent_still(&some, GLANCE).await, some);
        assert!(begun.elapsed() >= GLANCE, "{:?}", begun.elapsed());
        drop(other);
        // Its server is back: whoever waits hears of it, and it is asked anew from then on.
        let waits = answers(&nas, PATIENT * 30);
        let back = async {
            tokio::time::sleep(BRIEF).await;
            drop(silence);
        };
        assert!(tokio::join!(waits, back).0);
        assert!(answers(&nas, PATIENT).await);
        assert_eq!(looks(&nas), 2);
    }

    /// Of a share one thread waits, for all the folders of it, as they are written or over a link; and all of them have the
    /// answer once there is one.
    #[tokio::test]
    async fn one_thread_for_all_of_a_share() {
        let dir = tempfile::tempdir().unwrap();
        let top = std::fs::canonicalize(dir.path()).unwrap();
        let at = |name: &str| top.join(name).to_string_lossy().into_owned();
        std::fs::create_dir_all(at("nas/photos")).unwrap();
        std::os::unix::fs::symlink(at("nas/photos"), at("photos")).unwrap();
        let table = format!("40 1 0:40 / {} rw - nfs4 nas.lan:/x rw\n", at("nas"));
        let paths = crate::disks::tests::paths_in(&top);
        std::fs::write(&paths.mountinfo, table).unwrap();
        let silence = Silence::of(&top.join("nas"));
        let folders = ["nas", "nas/photos"].map(String::from).into_iter();
        let linked = (0..20).map(|year| format!("photos/{}", 2000 + year));
        let asked: Vec<Question> = folders.chain(linked).map(|name| ask_on(&paths, &at(&name))).collect();
        let ends = |within: Duration| asked.iter().map(move |(_, answer)| heard(answer.clone(), within));
        let all = futures_util::future::join_all(ends(BRIEF)).await;
        assert!(all.iter().all(|answered| !answered));
        let looks = || {
            let looks = lock(&LOOKS);
            let here = looks.iter().filter(|looked| looked.starts_with(&at("")));
            here.cloned().collect::<Vec<_>>()
        };
        assert_eq!(looks(), [at("nas")]);
        drop(silence);
        let all = futures_util::future::join_all(ends(PATIENT * 30)).await;
        assert!(all.iter().all(|answered| *answered));
        // On a busy machine one may come to ask when the answer was there already: it asks anew, of the share too.
        assert!(looks().iter().all(|looked| *looked == at("nas")), "{:?}", looks());
    }
}
