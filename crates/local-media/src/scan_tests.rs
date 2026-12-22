//! Real folders in a temporary directory, and made-up trees for what a file
//! system does not do on request.

use std::{
    collections::HashMap,
    fs, io,
    ops::ControlFlow,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use crate::{
    parse,
    scan::*,
    test_dir::TestDir,
    types::{EpisodeRef, Folder, FolderIndex, FolderState, Link, LocalFile, Place, Why},
};

fn folder(dir: &TestDir) -> Folder {
    Folder::new(
        "Test",
        Place::Path {
            path: dir.path().into(),
        },
    )
}

fn scan_with(dir: &TestDir, old: &FolderIndex, own: &[PathBuf], options: Options) -> Outcome {
    scan_path(
        &folder(dir),
        old,
        own,
        options,
        &AtomicBool::new(false),
        &mut |_| {},
    )
}

fn rescan(dir: &TestDir, old: &FolderIndex) -> Outcome {
    scan_with(dir, old, &[], Options::default())
}

fn first(dir: &TestDir) -> Outcome {
    rescan(dir, &FolderIndex::default())
}

fn names(index: &FolderIndex) -> Vec<&str> {
    index.files.iter().map(|file| &file.rel[..]).collect()
}

fn auto(id: &str) -> Link {
    let mut to = EpisodeRef::default();
    to.title.title_id = id.into();
    Link::Auto { to, why: Why::Id }
}

#[test]
fn finds_videos_and_leaves_the_rest() {
    let dir = TestDir::new();
    dir.video("Dune (2021)/Dune (2021).mkv");
    dir.video("Dune (2021)/Extras/Making of.mkv");
    dir.video("Dune (2021)/Dune-trailer.mkv");
    dir.video("Severance/Season 1/Severance.S01E01.mkv");
    dir.video("Severance/Season 1/@eaDir/Severance.S01E01.mkv");
    dir.video("Severance/.hidden/Severance.S01E02.mkv");
    dir.video("Severance/Season 1/Severance.S01E03.mkv.part");
    dir.write("Severance/Season 1/Severance.S01E04.mkv", b"tiny");
    dir.write("notes.txt", b"x");
    let found = first(&dir);
    assert_eq!(
        names(&found.index),
        [
            "Dune (2021)/Dune (2021).mkv",
            "Severance/Season 1/Severance.S01E01.mkv"
        ]
    );
    assert_eq!(found.state, FolderState::Ready);
    assert!(found.complete());
    assert_eq!(found.added.len(), 2);
    assert_eq!(found.stats.videos, 2);
    let file = &found.index.files[1];
    assert_eq!(file.parsed.title, "Severance");
    assert_eq!(
        StdTree::open_path(dir.path(), file).unwrap(),
        dir.path().join(&file.rel)
    );
}

#[test]
fn rescan_reports_changes_and_keeps_matches() {
    let dir = TestDir::new();
    dir.video("Show/Show.S01E01.mkv");
    dir.video("Show/Show.S01E02.mkv");
    let changed = dir.video("Show/Show.S01E03.mkv");
    let mut index = first(&dir).index;
    index.files[0].link = auto("tt1");
    index.files[2].link = auto("tt1");
    let same = rescan(&dir, &index);
    assert_eq!(same.index, index);
    assert!(same.added.is_empty() && same.changed.is_empty() && same.removed.is_empty());

    fs::File::options()
        .write(true)
        .open(changed)
        .unwrap()
        .set_len(3 << 20)
        .unwrap();
    fs::remove_file(dir.path().join("Show/Show.S01E02.mkv")).unwrap();
    dir.video("Show/Show.S01E04.mkv");
    let next = rescan(&dir, &index);
    assert_eq!(
        (next.added.len(), next.changed.len(), next.removed.len()),
        (1, 1, 1)
    );
    assert_eq!(next.removed[0], index.files[1].id);
    assert_eq!(next.index.files.len(), 3);
    assert_eq!(next.index.files[1].size, 3 << 20);
    assert_eq!(
        next.index.files[1].link,
        auto("tt1"),
        "the name still says the same"
    );
}

#[test]
fn nothing_is_forgotten_when_the_place_is_gone() {
    let dir = TestDir::new();
    dir.video("Show/Show.S01E01.mkv");
    let index = first(&dir).index;
    // An unmounted drive: the mount point is there, but empty.
    fs::remove_dir_all(dir.path().join("Show")).unwrap();
    let empty = rescan(&dir, &index);
    assert_eq!(
        (empty.state, &empty.index),
        (FolderState::NotConnected, &index)
    );
    assert!(!empty.complete() && empty.removed.is_empty());
    fs::remove_dir(dir.path()).unwrap();
    let gone = rescan(&dir, &index);
    assert_eq!(
        (gone.state, &gone.index),
        (FolderState::NotConnected, &index)
    );
    // A file with the name of the folder.
    fs::write(dir.path(), b"x").unwrap();
    assert_eq!(rescan(&dir, &index).state, FolderState::NotConnected);
    fs::remove_file(dir.path()).unwrap();
    // An empty folder without a past is just empty.
    fs::create_dir(dir.path()).unwrap();
    assert_eq!(first(&dir).state, FolderState::Ready);
    // Other content: the files really are gone.
    dir.write("notes.txt", b"x");
    let next = rescan(&dir, &index);
    assert_eq!((next.state, next.removed.len()), (FolderState::Ready, 1));
}

#[cfg(unix)]
#[test]
fn links_do_not_leave_loop_or_repeat() {
    use std::os::unix::fs::symlink;
    let dir = TestDir::new();
    let outside = TestDir::new();
    outside.video("Secret.S01E01.mkv");
    dir.video("Show/Show.S01E01.mkv");
    dir.video("Z/Movie (2001).mkv");
    symlink(dir.path(), dir.path().join("Show/loop")).unwrap();
    symlink("..", dir.path().join("Show/up")).unwrap();
    symlink(outside.path(), dir.path().join("away")).unwrap();
    symlink(
        outside.path().join("Secret.S01E01.mkv"),
        dir.path().join("Secret.S01E01.mkv"),
    )
    .unwrap();
    // Named so that it is listed before the real folder.
    symlink(dir.path().join("Z"), dir.path().join("A")).unwrap();
    symlink(
        dir.path().join("Z/Movie (2001).mkv"),
        dir.path().join("B (2001).mkv"),
    )
    .unwrap();
    symlink("nowhere", dir.path().join("broken.mkv")).unwrap();
    let found = first(&dir);
    assert_eq!(
        names(&found.index),
        ["Show/Show.S01E01.mkv", "Z/Movie (2001).mkv"]
    );
    assert!(found.complete());
}

#[cfg(unix)]
#[test]
fn a_link_as_the_folder_itself_works() {
    let dir = TestDir::new();
    let place = TestDir::new();
    dir.video("Movie (2001).mkv");
    let link = place.path().join("link");
    std::os::unix::fs::symlink(dir.path(), &link).unwrap();
    let folder = Folder::new("Link", Place::Path { path: link });
    let old = FolderIndex::default();
    let found = scan_path(
        &folder,
        &old,
        &[],
        Options::default(),
        &false.into(),
        &mut |_| {},
    );
    assert_eq!(names(&found.index), ["Movie (2001).mkv"]);
}

#[cfg(target_os = "linux")]
#[test]
fn names_that_are_not_unicode_can_be_opened() {
    use std::os::unix::ffi::OsStrExt;
    let dir = TestDir::new();
    // "mačka" in the old Croatian code page.
    let name = std::ffi::OsStr::from_bytes(b"Crna ma\xe8ka");
    let path = dir.path().join(name).join(name).with_extension("mkv");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::File::create(&path).unwrap().set_len(2 << 20).unwrap();
    let index = first(&dir).index;
    assert_eq!(index.files.len(), 1);
    assert_eq!(
        StdTree::open_path(dir.path(), &index.files[0]).unwrap(),
        path
    );
    let text = serde_json::to_string(&index).unwrap();
    assert_eq!(serde_json::from_str::<FolderIndex>(&text).unwrap(), index);
    assert_eq!(rescan(&dir, &index).index, index);
}

#[test]
fn paths_from_the_index_stay_inside() {
    for (rel, doc) in [
        ("../secret.mkv", None),
        ("/etc/passwd", None),
        ("a/../../b.mkv", None),
        ("a.mkv", Some("/etc/passwd")),
        ("a.mkv", Some("hex-path:zz")),
        // "../a"
        ("a.mkv", Some("hex-path:2e2e2f61")),
    ] {
        let file = LocalFile {
            rel: rel.into(),
            doc: doc.map(str::to_owned),
            ..LocalFile::default()
        };
        assert_eq!(
            StdTree::open_path("/videos".as_ref(), &file),
            None,
            "{rel} {doc:?}"
        );
    }
}

#[test]
fn own_folders_are_left_out_and_refused() {
    let dir = TestDir::new();
    dir.video("Nova/downloads/Show.S01E01.mkv");
    dir.video("Movie (2001).mkv");
    let own = [
        dir.path().join("Nova/downloads"),
        dir.path().join("missing"),
    ];
    let found = scan_with(&dir, &FolderIndex::default(), &own, Options::default());
    assert_eq!(names(&found.index), ["Movie (2001).mkv"]);

    let none: &[Folder] = &[];
    assert_eq!(
        check_new_folder(&own[0], &own, none),
        Err(AddError::OwnFolder)
    );
    fs::create_dir(own[0].join("deeper")).unwrap();
    assert_eq!(
        check_new_folder(&own[0].join("deeper"), &own, none),
        Err(AddError::OwnFolder)
    );
    assert_eq!(check_new_folder(dir.path(), &own, none), Ok(()));
    assert_eq!(
        check_new_folder(&own[1], &own, none),
        Err(AddError::NotFound)
    );
    let added = [folder(&dir)];
    let id = added[0].id.clone();
    assert_eq!(
        check_new_folder(dir.path(), &own, &added),
        Err(AddError::Covered(id.clone()))
    );
    let above = dir.path().parent().unwrap();
    assert_eq!(
        check_new_folder(above, &own, &added),
        Err(AddError::Covers(id))
    );
}

#[test]
fn limits_keep_what_was_found_and_known() {
    let dir = TestDir::new();
    for number in 1..=6 {
        dir.video(&format!("Show {number}/Show.S01E0{number}.mkv"));
    }
    let index = first(&dir).index;
    let limited = |options: Options, old: &FolderIndex| scan_with(&dir, old, &[], options);
    let videos = |max_videos| Options {
        max_videos,
        ..Options::default()
    };
    let some = limited(videos(3), &FolderIndex::default());
    assert_eq!(
        (some.limit, some.state),
        (Some(Limit::Videos), FolderState::TooManyFiles)
    );
    assert_eq!(some.index.files.len(), 3);
    assert_eq!(limited(videos(6), &FolderIndex::default()).limit, None);

    let entries = Options {
        max_entries: 8,
        ..Options::default()
    };
    let some = limited(entries.clone(), &FolderIndex::default());
    assert_eq!(
        (some.limit, some.index.files.len()),
        (Some(Limit::Entries), 2)
    );
    // The rest was not looked at, so it is not gone.
    let some = limited(entries, &index);
    assert_eq!(some.index, index);
    assert!(some.removed.is_empty());

    let time = Options {
        max_time: Duration::ZERO,
        ..Options::default()
    };
    let none = limited(time, &index);
    assert_eq!((none.limit, &none.index), (Some(Limit::Time), &index));

    let flat = Options {
        max_depth: 0,
        ..Options::default()
    };
    let none = limited(flat, &FolderIndex::default());
    assert_eq!(
        (none.limit, none.stats.too_deep, none.index.files.len()),
        (None, 6, 0)
    );
}

#[test]
fn cancel_keeps_the_old_index() {
    let dir = TestDir::new();
    dir.video("A/Show.S01E01.mkv");
    dir.video("B/Show.S01E02.mkv");
    let index = first(&dir).index;
    let cancel = AtomicBool::new(false);
    let options = Options {
        progress_every: Duration::ZERO,
        ..Options::default()
    };
    fs::remove_file(dir.path().join("A/Show.S01E01.mkv")).unwrap();
    fs::remove_file(dir.path().join("B/Show.S01E02.mkv")).unwrap();
    let mut calls = 0;
    // Stops after the root and "A".
    let outcome = scan_path(&folder(&dir), &index, &[], options, &cancel, &mut |_| {
        calls += 1;
        cancel.store(calls == 2, Ordering::Relaxed);
    });
    assert!(outcome.cancelled && !outcome.complete());
    assert_eq!(names(&outcome.index), ["B/Show.S01E02.mkv"]);
}

#[test]
fn progress_hands_out_every_file_once() {
    let dir = TestDir::new();
    for number in 1..=5 {
        dir.video(&format!("S{number}/Show.S0{number}E01.mkv"));
    }
    let run = |every: Duration| {
        let (mut calls, mut files) = (0, Vec::new());
        let options = Options {
            progress_every: every,
            ..Options::default()
        };
        let old = FolderIndex::default();
        scan_path(
            &folder(&dir),
            &old,
            &[],
            options,
            &false.into(),
            &mut |progress| {
                calls += 1;
                files.extend(progress.batch.iter().map(|file| file.rel.clone()));
                assert_eq!(progress.stats.videos, files.len());
            },
        );
        files.sort();
        files.dedup();
        assert_eq!(files.len(), 5);
        calls
    };
    assert!(run(Duration::ZERO) > 5);
    assert_eq!(run(Duration::from_secs(60)), 1);
}

#[test]
fn nfo_ids() {
    let dir = TestDir::new();
    let id = |id: &str| format!("<uniqueid type=\"imdb\">{id}</uniqueid>").into_bytes();
    dir.video("Show/Season 1/Show.S01E01.mkv");
    dir.write("Show/tvshow.nfo", &id("tt0000001"));
    dir.write("Show/Season 1/Show.S01E01.nfo", &id("tt0000002"));
    dir.video("Heat/heat.mkv");
    dir.write("Heat/movie.nfo", &id("tt0000003"));
    dir.video("Mixed/A (2001).mkv");
    dir.video("Mixed/B (2002).mkv");
    dir.write("Mixed/movie.nfo", &id("tt0000004"));
    dir.write("Mixed/A (2001).nfo", &id("tt0000005"));
    dir.video("Named (2003) [tt0000006].mkv");
    dir.write("Named (2003) [tt0000006].nfo", &id("tt0000007"));
    let ids = |index: &FolderIndex| -> Vec<String> {
        let ids = index
            .files
            .iter()
            .map(|file| file.title_ids().imdb.unwrap_or_default());
        ids.collect()
    };
    let mut index = first(&dir).index;
    assert_eq!(
        ids(&index),
        ["tt0000003", "tt0000005", "", "tt0000006", "tt0000001"]
    );

    // Unchanged files are not read again: a changed copy in the index stays.
    index
        .nfo
        .iter_mut()
        .for_each(|nfo| nfo.ids.imdb = Some("tt0000009".into()));
    index
        .files
        .iter_mut()
        .for_each(|file| file.link = auto("tt1"));
    index.files[4].link = Link::Ignored;
    let next = rescan(&dir, &index);
    assert_eq!(
        ids(&next.index),
        ["tt0000009", "tt0000009", "", "tt0000006", "tt0000009"]
    );
    // Other ids mean another look, except where the user decided.
    let links: Vec<bool> = next
        .index
        .files
        .iter()
        .map(|file| file.link == Link::None)
        .collect();
    assert_eq!(links, [true, true, false, true, false]);
    fs::remove_file(dir.path().join("Heat/movie.nfo")).unwrap();
    assert_eq!(ids(&rescan(&dir, &next.index).index)[0], "");
}

#[test]
fn subtitles_next_to_the_video() {
    let dir = TestDir::new();
    let subs = |path: &str| dir.write(path, b"1\n00:00:01,000 --> 00:00:02,000\nx\n");
    dir.video("Heat (1995)/Heat (1995).mkv");
    subs("Heat (1995)/Subs/2_English.srt");
    subs("Heat (1995)/Subs/3_Croatian.srt");
    dir.video("Show/Show.S01E01.mkv");
    dir.video("Show/Show.S01E02.mkv");
    subs("Show/Show.S01E01.hr.srt");
    subs("Show/Show.S01E01.en.forced.ass");
    subs("Show/Show.S01E03.hr.srt");
    subs("Show/Subs/Show.S01E02/2_English.srt");
    subs("Show/Subs/English.srt");
    dir.video("Solo (2018)/Solo (2018).mkv");
    subs("Solo (2018)/anything.vtt");
    dir.write("Solo (2018)/empty.txt", b"");
    let index = first(&dir).index;
    let found: Vec<Vec<String>> = index
        .files
        .iter()
        .map(|file| {
            let label = |sub: &crate::Sidecar| {
                let language = sub.language.as_deref().unwrap_or("?");
                let forced = if sub.forced { " forced" } else { "" };
                format!("{language} {}{forced}", sub.format)
            };
            file.subs.iter().map(label).collect()
        })
        .collect();
    assert_eq!(
        found,
        [
            vec!["en srt", "hr srt"],
            vec!["en ass forced", "hr srt"],
            vec!["en srt"],
            vec!["? vtt"]
        ]
    );
    // A new subtitle appears without a change of the video.
    subs("Show/Show.S01E02.de.srt");
    assert_eq!(rescan(&dir, &index).index.files[2].subs.len(), 2);
}

#[test]
fn blu_ray_folders_give_one_movie() {
    let dir = TestDir::new();
    dir.video("Heat (1995)/BDMV/STREAM/00001.m2ts");
    let long = dir.video("Heat (1995)/BDMV/STREAM/00002.m2ts");
    fs::File::options()
        .write(true)
        .open(long)
        .unwrap()
        .set_len(9 << 20)
        .unwrap();
    let index = first(&dir).index;
    assert_eq!(names(&index), ["Heat (1995)/BDMV/STREAM/00002.m2ts"]);
    let parsed = &index.files[0].parsed;
    assert_eq!((&parsed.title[..], parsed.year), ("Heat", Some(1995)));
}

#[test]
fn a_newer_parser_reads_the_names_again() {
    let dir = TestDir::new();
    dir.video("Show.S01E01.mkv");
    let mut index = first(&dir).index;
    index.parser = parse::VERSION - 1;
    index.files[0].parsed.title = "Old".into();
    index.files[0].link = auto("tt1");
    let next = rescan(&dir, &index);
    assert_eq!(next.index.parser, parse::VERSION);
    assert_eq!(next.index.files[0].parsed.title, "Show");
    assert_eq!(next.index.files[0].link, Link::None);
    // Also for rows that were not reached.
    let time = Options {
        max_time: Duration::ZERO,
        ..Options::default()
    };
    let next = scan_with(&dir, &index, &[], time);
    assert_eq!(next.index.files[0].parsed.title, "Show");
}

/// A tree that answers like an Android provider and can fail on request.
#[derive(Default)]
struct FakeTree {
    dirs: HashMap<String, Vec<Entry>>,
    /// Listing stops with this error after all entries were given.
    broken: Vec<String>,
}

impl FakeTree {
    fn add(&mut self, path: &str) {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        let entry = Entry {
            name: name.into(),
            doc: Some(format!("doc:{path}")),
            is_dir: !name.contains('.'),
            is_link: false,
            meta: Some(Meta {
                size: 2 << 20,
                mtime: 5,
            }),
        };
        self.dirs.entry(dir.into()).or_default().push(entry);
    }

    fn scan(&self, old: &FolderIndex) -> Outcome {
        scan(
            self,
            "f",
            old,
            &Options::android(),
            &false.into(),
            &mut |_| {},
        )
    }
}

impl Tree for FakeTree {
    fn list(
        &self,
        dir: &Node,
        each: &mut dyn FnMut(Entry) -> ControlFlow<()>,
    ) -> Result<(), ListError> {
        assert_eq!(
            dir.doc.is_none(),
            dir.rel.is_empty(),
            "folders keep their document id"
        );
        for entry in self.dirs.get(&dir.rel).into_iter().flatten() {
            if each(entry.clone()).is_break() {
                return Ok(());
            }
        }
        if self.broken.contains(&dir.rel) {
            return Err(ListError::NoPermission);
        }
        Ok(())
    }

    fn meta(&self, _: &Node) -> io::Result<Meta> {
        panic!("the listing had it already")
    }

    fn read_head(&self, _: &Node, _: usize) -> io::Result<Vec<u8>> {
        Err(io::ErrorKind::Other.into())
    }
}

#[test]
fn unreadable_folders_keep_their_files() {
    let mut tree = FakeTree::default();
    for path in [
        "A",
        "B",
        "A/Show.S01E01.mkv",
        "A/Show.S01E02.mkv",
        "B/Film (2001).mkv",
        "A/tvshow.nfo",
    ] {
        tree.add(path);
    }
    let index = tree.scan(&FolderIndex::default()).index;
    assert_eq!(index.files.len(), 3);
    assert_eq!(index.files[0].doc.as_deref(), Some("doc:A/Show.S01E01.mkv"));
    assert!(index.nfo.is_empty(), "an unread file is tried again");

    // "A" fails half way, "B" is really empty.
    tree.dirs.get_mut("A").unwrap().truncate(1);
    tree.dirs.remove("B");
    tree.broken = vec!["A".into()];
    let next = tree.scan(&index);
    assert_eq!(
        names(&next.index),
        ["A/Show.S01E01.mkv", "A/Show.S01E02.mkv"]
    );
    assert_eq!((next.stats.failed_dirs, next.removed.len()), (1, 1));
    assert!(!next.complete());

    // The folder "A" itself is gone from a listing that worked.
    tree.dirs.get_mut("").unwrap().remove(0);
    assert_eq!(tree.scan(&index).index.files.len(), 0);

    // Permission taken back.
    let closed = FakeTree {
        broken: vec![String::new()],
        ..FakeTree::default()
    };
    let next = closed.scan(&index);
    assert_eq!(
        (next.state, &next.index),
        (FolderState::NoPermission, &index)
    );
}

#[test]
fn ids_do_not_depend_on_android_document_ids() {
    let mut tree = FakeTree::default();
    tree.add("Show.S01E01.mkv");
    let first = tree.scan(&FolderIndex::default()).index;
    tree.dirs.get_mut("").unwrap()[0].doc = Some("doc:other".into());
    let next = tree.scan(&first);
    assert_eq!(next.index.files[0].id, first.files[0].id);
    assert_eq!(next.index.files[0].doc.as_deref(), Some("doc:other"));
    assert!(next.added.is_empty());
}
