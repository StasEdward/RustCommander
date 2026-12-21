//! Copy and move jobs with an SSH server at one end or both: download, upload, and within
//! the server.
//!
//! One file at a time (a connection is one stream anyway), through a temporary file next to
//! the target that then takes its name: a connection that breaks leaves the old file whole.
//! The questions, the progress and cancelling are those of the other jobs.
//!
//! Names that come from the server never make a path outside the target folder: each is one
//! component, with what Windows does not allow replaced.

use super::*;
use crate::copy::plan::{PlanDir, leaf_name};
use crate::remote::{filetime as to_ticks, split_place};
use crate::sftp::{self, Attrs, Sftp};
use std::io::{Read, Write};

const E_NOT_FOUND: i32 = 0x8007_0002_u32 as i32;

/// A Windows time as the server counts.
fn to_unix(ticks: u64) -> u32 {
    const EPOCH: u64 = 11_644_473_600;
    const TICKS: u64 = 10_000_000;
    u32::try_from((ticks / TICKS).saturating_sub(EPOCH)).unwrap_or(u32::MAX)
}

/// What went wrong: the code the questions know, and the server's words.
struct Wrong {
    hr: i32,
    detail: Option<String>,
}

impl From<i32> for Wrong {
    fn from(hr: i32) -> Wrong {
        Wrong { hr, detail: None }
    }
}

impl From<sftp::Error> for Wrong {
    fn from(e: sftp::Error) -> Wrong {
        match e {
            sftp::Error::Status {
                code: sftp::NO_SUCH_FILE,
                ..
            } => E_NOT_FOUND.into(),
            sftp::Error::Status {
                code: sftp::PERMISSION_DENIED,
                ..
            } => E_ACCESSDENIED.into(),
            e => Wrong {
                hr: E_REMOTE,
                detail: Some(e.to_string()),
            },
        }
    }
}

impl From<std::io::Error> for Wrong {
    fn from(e: std::io::Error) -> Wrong {
        if let Some(e) = e.get_ref().and_then(|e| e.downcast_ref::<sftp::Error>()) {
            return e.clone().into();
        }
        match e.raw_os_error() {
            Some(code) => (0x8007_0000_u32 | (code as u32 & 0xFFFF)) as i32,
            None => E_ACCESSDENIED,
        }
        .into()
    }
}

/// What is at a place, on disk or on the server.
#[derive(Clone, Copy)]
struct Found {
    dir: bool,
    size: u64,
    /// Windows' ticks.
    mtime: u64,
    /// Windows' attributes of a file on disk.
    attrs: u32,
    /// The server's permissions.
    mode: u32,
}

impl Found {
    fn on_server(a: Attrs) -> Found {
        Found {
            dir: a.is_dir(),
            size: a.size,
            mtime: to_ticks(a.mtime),
            attrs: 0,
            mode: a.mode,
        }
    }
}

/// The path on the server; `/` is never asked for.
fn path_of(p: &WPath) -> Vec<u8> {
    split_place(p).map_or_else(|| b"/".to_vec(), |(_, path)| path)
}

struct Remote<'a> {
    sftp: &'a Sftp,
    job: &'a Job<'a>,
    lane: &'a Lane,
}

/// Runs a job with `spec.remote`.
pub(super) fn run(
    id: u64,
    spec: &JobSpec,
    sh: &Shared,
    events: &Sender<(u64, JobEvent)>,
    wake: &(dyn Fn() + Send + Sync),
    sftp: &Sftp,
) -> Summary {
    let mut summary = empty_summary();
    *lock(&sh.state) = JobState::Scanning;
    let lane = Arc::new(Lane::default());
    *lock(&sh.lanes) = vec![lane.clone()];
    let moving = spec.kind == Kind::Move;
    let from_server = spec.sources.iter().any(WPath::is_remote);
    let within = from_server && spec.target.folder().is_remote();

    // Within the server what is not in the way moves as it is, whole folders at once.
    let mut rest = JobSpec {
        sources: Vec::new(),
        ..spec.clone()
    };
    let mut renamed = 0;
    for s in &spec.sources {
        let to = spec.target.dest_of(s);
        let free = || sftp.lstat(&path_of(&to)).is_err_and(|e| e.is_missing());
        if within
            && moving
            && spec.mask.is_match_all()
            && free()
            && sftp.rename(&path_of(s), &path_of(&to)).is_ok()
        {
            renamed += 1;
        } else {
            rest.sources.push(s.clone());
        }
    }
    let plan = if from_server {
        scan_server(sftp, &rest, &sh.ctl.cancel)
    } else {
        scan(&rest.sources, &rest.target, &rest.mask, &sh.ctl.cancel)
    };
    summary.links_not_copied = plan.links_skipped.clone();
    sh.files_total
        .store(plan.files.len() as u64, Ordering::Relaxed);
    sh.bytes_total.store(plan.bytes, Ordering::Relaxed);
    *lock(&sh.state) = JobState::Running;

    let job = Job::new(id, &rest, sh, events, wake, &plan);
    let run = Remote {
        sftp,
        job: &job,
        lane: &lane,
    };
    if !sh.ctl.is_cancelled() && run.make_root() {
        run.make_dirs();
        run.copy_files();
        if !spec.target.folder().is_remote() {
            job.set_dir_times();
        }
        if moving {
            run.remove_emptied();
        }
    }
    let links = std::mem::take(&mut summary.links_not_copied);
    let mut summary = job.finish(summary);
    summary.links_not_copied = links;
    summary.files_copied += renamed;
    summary
}

/// `plan::scan` for sources on the server.
fn scan_server(sftp: &Sftp, spec: &JobSpec, cancel: &AtomicBool) -> Plan {
    let to_disk = !spec.target.folder().is_remote();
    // One name of the server as a component of the target.
    let component = |name: &[u16]| -> Vec<u16> {
        if to_disk {
            let text = String::from_utf16_lossy(name);
            wide(&crate::archive::names::sanitize_component(&text))
        } else {
            name.to_vec()
        }
    };
    let mut plan = Plan::default();
    for source in &spec.sources {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let attrs = match sftp.stat(&path_of(source)) {
            Ok(a) => a,
            Err(e) => {
                plan.unreadable.push((source.clone(), Wrong::from(e).hr));
                continue;
            }
        };
        let leaf = leaf_name(source);
        let dest = match &spec.target {
            Target::Into(dir) => dir.join(&component(&leaf)),
            other => other.dest_of(source),
        };
        if !attrs.is_dir() {
            if spec.mask.matches(&leaf) {
                add_file(&mut plan, source.clone(), dest, attrs, None);
            }
            continue;
        }
        let root = plan.dirs.len();
        plan.dirs.push(plan_dir(source.clone(), dest, attrs));
        let mut stack = vec![root];
        while let Some(at) = stack.pop() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let (src, dst) = (plan.dirs[at].source.clone(), plan.dirs[at].target.clone());
            let mut entries = Vec::new();
            let listed = sftp.read_dir(&path_of(&src), &mut |e| {
                entries.extend(e);
                !cancel.load(Ordering::Relaxed)
            });
            if let Err(e) = listed {
                plan.unreadable.push((src, Wrong::from(e).hr));
                continue;
            }
            for e in entries {
                let name = crate::remote::name_to_wide(&e.name);
                let (from, to) = (src.join(&name), dst.join(&component(&name)));
                if e.attrs.is_dir() {
                    stack.push(plan.dirs.len());
                    plan.dirs.push(plan_dir(from, to, e.attrs));
                } else if !e.attrs.is_file() {
                    // Links below a folder are not followed (they may lead anywhere, round
                    // in circles too); devices and the like are no files.
                    plan.links_skipped.push(from);
                } else if spec.mask.matches(&name) {
                    add_file(&mut plan, from, to, e.attrs, Some(at));
                }
            }
        }
    }
    plan
}

fn plan_dir(source: WPath, target: WPath, a: Attrs) -> PlanDir {
    PlanDir {
        source,
        target,
        attrs: ATTR_DIRECTORY,
        mtime: to_ticks(a.mtime),
        has_files: false,
    }
}

fn add_file(plan: &mut Plan, source: WPath, target: WPath, a: Attrs, dir: Option<usize>) {
    plan.bytes += a.size;
    plan.files.push(PlanFile {
        source,
        target,
        size: a.size,
        mtime: to_ticks(a.mtime),
        attrs: 0,
        is_link: false,
        dir_index: dir,
    });
}

impl Remote<'_> {
    /// What is at `p`; None: nothing.
    fn find(&self, p: &WPath) -> Result<Option<Found>, Wrong> {
        if !p.is_remote() {
            return Ok(stat(p).map(|s| Found {
                dir: s.attrs & ATTR_DIRECTORY != 0,
                size: s.size,
                mtime: s.mtime,
                attrs: s.attrs,
                mode: 0,
            }));
        }
        match self.sftp.stat(&path_of(p)) {
            Ok(a) => Ok(Some(Found::on_server(a))),
            // A broken link is in the way too.
            Err(e) if e.is_missing() => match self.sftp.lstat(&path_of(p)) {
                Ok(a) => Ok(Some(Found::on_server(a))),
                Err(e) if e.is_missing() => Ok(None),
                Err(e) => Err(e.into()),
            },
            Err(e) => Err(e.into()),
        }
    }

    /// Creates the folder `p`; one that is there is fine.
    fn make_dir(&self, p: &WPath) -> Result<bool, Wrong> {
        if !p.is_remote() {
            return create_dir(p).map_err(Wrong::from);
        }
        match self.sftp.make_dir(&path_of(p)) {
            Ok(()) => Ok(true),
            // Servers do not say "it exists" in a way of its own.
            Err(e) => match self.find(p)? {
                Some(f) if f.dir => Ok(false),
                _ => Err(e.into()),
            },
        }
    }

    fn make_dir_all(&self, p: &WPath) -> Result<(), Wrong> {
        if self.find(p)?.is_some_and(|f| f.dir) {
            return Ok(());
        }
        if let Some((parent, _)) = p.parent() {
            self.make_dir_all(&parent)?;
        }
        self.make_dir(p).map(|_| ())
    }

    /// Asks about an error.
    fn ask(&self, path: &WPath, e: Wrong) -> Choice {
        *lock(&self.job.detail) = e.detail;
        self.job.ask_error(path, e.hr, false, false)
    }

    /// The folder the items go into.
    fn make_root(&self) -> bool {
        let root = self.job.spec.target.folder();
        loop {
            let Err(e) = self.make_dir_all(&root) else {
                return true;
            };
            if !matches!(self.ask(&root, e), Choice::Retry) {
                self.job.ctl().cancel();
                return false;
            }
        }
    }

    fn make_dirs(&self) {
        for (i, d) in self.job.plan.dirs.iter().enumerate() {
            if self.job.ctl().is_cancelled() {
                return;
            }
            let top = self.job.dir_top[i];
            let above = self.job.dir_parent[i];
            let skipped = above.is_some_and(|a| self.job.dir_skipped[a].load(Ordering::Relaxed));
            let made = !skipped
                && loop {
                    match self.make_dir(&d.target) {
                        Ok(new) => {
                            self.job.dir_created[i].store(new, Ordering::Relaxed);
                            self.job.dir_made[i].store(true, Ordering::Relaxed);
                            break true;
                        }
                        Err(e) => {
                            let hr = e.hr;
                            match self.ask(&d.target, e) {
                                Choice::Retry => continue,
                                Choice::Skip => {
                                    lock(&self.job.totals).skipped.push(d.source.clone())
                                }
                                Choice::SkipSilently => {
                                    lock(&self.job.totals).failed.push((d.source.clone(), hr));
                                }
                                Choice::Stop => return,
                            }
                            break false;
                        }
                    }
                };
            if !made {
                self.job.dir_skipped[i].store(true, Ordering::Relaxed);
                self.job.trouble(top);
            }
        }
    }

    fn copy_files(&self) {
        let job = self.job;
        for (i, f) in job.plan.files.iter().enumerate() {
            if !job.ctl().wait_if_paused() {
                return;
            }
            let top = job.file_top[i];
            let dropped = f
                .dir_index
                .is_some_and(|d| job.dir_skipped[d].load(Ordering::Relaxed));
            if dropped {
                job.trouble(top);
                job.pass(f.size);
                continue;
            }
            *lock(&self.lane.current) = Some((f.source.clone(), f.target.clone()));
            self.lane.busy.store(true, Ordering::Relaxed);
            let outcome = loop {
                let e = match self.copy_one(f) {
                    Ok(o) => break o,
                    Err(e) => e,
                };
                if e.hr == super::super::file::E_ABORTED || job.ctl().is_cancelled() {
                    break Outcome::Stopped;
                }
                let hr = e.hr;
                match self.ask(&f.source, e) {
                    Choice::Retry => continue,
                    Choice::Skip => lock(&job.totals).skipped.push(f.source.clone()),
                    Choice::SkipSilently => {
                        lock(&job.totals).failed.push((f.source.clone(), hr));
                    }
                    Choice::Stop => break Outcome::Stopped,
                }
                break Outcome::NotCopied;
            };
            self.lane.busy.store(false, Ordering::Relaxed);
            match outcome {
                Outcome::Copied => {
                    lock(&job.totals).files_copied += 1;
                    job.sh.files_done.fetch_add(1, Ordering::Relaxed);
                }
                Outcome::NotCopied => {
                    job.trouble(top);
                    job.pass(f.size);
                }
                Outcome::Stopped => return,
            }
        }
    }

    /// Copies (or moves) one file.
    fn copy_one(&self, f: &PlanFile) -> Result<Outcome, Wrong> {
        let job = self.job;
        if f.source == f.target {
            lock(&job.totals)
                .failed
                .push((f.source.clone(), E_SAME_FILE));
            return Ok(Outcome::NotCopied);
        }
        let mut target = f.target.clone();
        let mut old = self.find(&target)?;
        if let Some(there) = old {
            if there.dir {
                return Err(E_IS_FOLDER.into());
            }
            let decision = job.decide_conflict(ConflictInfo {
                source: f.source.clone(),
                target: f.target.clone(),
                src_size: f.size,
                src_mtime: f.mtime,
                dst_size: there.size,
                dst_mtime: there.mtime,
                dst_attrs: there.attrs,
                dst_encrypted: false,
            });
            match decision {
                None => return Ok(Outcome::Stopped),
                Some(Decision::Copy | Decision::Overwrite) => {}
                Some(Decision::Skip | Decision::AskUser) => {
                    lock(&job.totals).skipped.push(f.source.clone());
                    return Ok(Outcome::NotCopied);
                }
                Some(Decision::Rename(_)) => {
                    let Some((dir, name)) = target.parent() else {
                        return Err(E_ACCESSDENIED.into());
                    };
                    // One that cannot be looked at is taken to be there.
                    let free = auto_rename(&name, false, &|n| {
                        !matches!(self.find(&dir.join(n)), Ok(None))
                    });
                    target = dir.join(&free);
                    old = None;
                }
            }
        }
        let moving = job.spec.kind == Kind::Move;
        if moving && f.source.is_remote() && target.is_remote() {
            // The file moves as it is.
            let (from, to) = (path_of(&f.source), path_of(&target));
            match old {
                Some(_) => self.sftp.replace(&from, &to)?,
                None => self.sftp.rename(&from, &to)?,
            }
            job.sh.bytes_passed.fetch_add(f.size, Ordering::Relaxed);
            return Ok(Outcome::Copied);
        }
        self.transfer(f, &target, old)?;
        if moving {
            self.remove_source(f);
        }
        Ok(Outcome::Copied)
    }

    /// Copies the contents of `f` to a temporary file next to `target`, which then takes the
    /// target's place (`old`: what is there now).
    fn transfer(&self, f: &PlanFile, target: &WPath, old: Option<Found>) -> Result<(), Wrong> {
        // A link on the server stays a link: what it leads to is written.
        let target = &match (target.is_remote(), old) {
            (true, Some(_)) => self.behind_link(target)?,
            _ => target.clone(),
        };
        let (dir, _) = target.parent().ok_or(E_ACCESSDENIED)?;
        let temp = dir.join(&if target.is_remote() {
            wide(&temp_text())
        } else {
            temp_name(&dir)
        });
        let c = &self.lane.counters;
        c.file_done.store(0, Ordering::Relaxed);
        c.file_total.store(f.size, Ordering::Relaxed);
        let done = self
            .pour(f, &temp)
            .and_then(|()| self.put_in_place(f, &temp, target, old));
        if done.is_err() {
            let credited = c.file_done.swap(0, Ordering::Relaxed);
            c.bytes_done.fetch_sub(credited, Ordering::Relaxed);
            if temp.is_remote() {
                let _ = self.sftp.remove_file(&path_of(&temp));
            } else {
                let _ = delete_file(&temp);
            }
        }
        done
    }

    /// Where writing to `target` goes: the file a link leads to.
    fn behind_link(&self, target: &WPath) -> Result<WPath, Wrong> {
        let path = path_of(target);
        if !self.sftp.lstat(&path)?.is_link() {
            return Ok(target.clone());
        }
        let Some((key, _)) = split_place(target) else {
            return Ok(target.clone());
        };
        Ok(crate::remote::place(&key, &self.sftp.real_path(&path)?))
    }

    /// The contents of `f` into the new file `temp`.
    fn pour(&self, f: &PlanFile, temp: &WPath) -> Result<(), Wrong> {
        let mut from: Box<dyn Read> = if f.source.is_remote() {
            Box::new(self.sftp.reader(&path_of(&f.source))?)
        } else {
            Box::new(std::fs::File::open(f.source.to_extended_os())?)
        };
        if temp.is_remote() {
            let mut to = self.sftp.writer(&path_of(temp))?;
            self.pump(&mut *from, &mut to)?;
            to.finish()?;
        } else {
            let mut to = std::fs::File::create_new(temp.to_extended_os())?;
            self.pump(&mut *from, &mut to)?;
            to.flush()?;
        }
        Ok(())
    }

    fn pump(&self, from: &mut dyn Read, to: &mut dyn Write) -> Result<(), Wrong> {
        let c = &self.lane.counters;
        let mut buf = vec![0u8; 128 << 10];
        loop {
            if !self.job.ctl().wait_if_paused() {
                return Err(super::super::file::E_ABORTED.into());
            }
            let n = match from.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            to.write_all(&buf[..n])?;
            c.file_done.fetch_add(n as u64, Ordering::Relaxed);
            c.bytes_done.fetch_add(n as u64, Ordering::Relaxed);
        }
    }

    fn put_in_place(
        &self,
        f: &PlanFile,
        temp: &WPath,
        target: &WPath,
        old: Option<Found>,
    ) -> Result<(), Wrong> {
        if !temp.is_remote() {
            set_mtime(temp, f.mtime);
            let blocking = old.map_or(0, |o| o.attrs) & BLOCKING_ATTRS;
            let kept = old.map_or(0, |o| o.attrs) & SETTABLE_ATTRS;
            if blocking != 0 {
                set_attrs(target, kept & !blocking);
            }
            return move_replace(temp, target).map_err(|hr| {
                if blocking != 0 {
                    set_attrs(target, kept);
                }
                hr.into()
            });
        }
        let (from, to) = (path_of(temp), path_of(target));
        // Neither is worth failing for.
        if let Some(o) = old.filter(|o| o.mode != 0) {
            let _ = self.sftp.set_mode(&from, o.mode);
        }
        let _ = self.sftp.set_mtime(&from, to_unix(f.mtime));
        match old {
            Some(_) => self.sftp.replace(&from, &to)?,
            None => self.sftp.rename(&from, &to)?,
        }
        Ok(())
    }

    /// A moved file has arrived: its source goes.
    fn remove_source(&self, f: &PlanFile) {
        let gone = if f.source.is_remote() {
            let path = path_of(&f.source);
            self.sftp.remove_file(&path).map_err(|e| Wrong::from(e).hr)
        } else {
            delete_file(&f.source)
        };
        if let Err(hr) = gone {
            lock(&self.job.totals).failed.push((f.source.clone(), hr));
        }
    }

    /// The folders of a move that are empty now go, the deepest first. One that still holds
    /// something (skipped, or a link) stays.
    fn remove_emptied(&self) {
        for d in self.job.plan.dirs.iter().rev() {
            if self.job.ctl().is_cancelled() {
                return;
            }
            if d.source.is_remote() {
                let _ = self.sftp.remove_dir(&path_of(&d.source));
            } else {
                let _ = std::fs::remove_dir(d.source.to_extended_os());
            }
        }
    }
}

/// A name for a temporary file on the server.
fn temp_text() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!(".~sc{:x}-{:x}-{n}.sc-tmp", std::process::id(), nanos)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::place;
    use crate::sftp::tests::{Dir, server};
    use std::sync::mpsc::channel;

    fn wp(p: &std::path::Path) -> WPath {
        WPath::parse(&p.to_string_lossy()).unwrap()
    }

    fn at(d: &Dir, name: &str) -> WPath {
        place("test", &d.path(name))
    }

    /// Runs a job, answering conflicts with `answer`.
    fn job(
        sftp: &Sftp,
        kind: Kind,
        sources: Vec<WPath>,
        target: Target,
        answer: ConflictAnswer,
    ) -> Summary {
        let spec = JobSpec {
            kind,
            sources,
            source_archive: None,
            password: None,
            target_archive: None,
            pack: None,
            archive_edit: None,
            remote: Some(sftp.clone()),
            target,
            mask: MaskSet::parse_names("*.*"),
            mode: OverwriteMode::Ask,
        };
        let (tx, rx) = channel();
        let handle = start(spec, tx, Arc::new(|| {}));
        loop {
            match rx
                .recv_timeout(std::time::Duration::from_secs(30))
                .unwrap()
                .1
            {
                JobEvent::Conflict(_) => handle.answer_conflict(answer),
                JobEvent::Error(e) => panic!("{e:?}"),
                JobEvent::Finished(s) => return s,
            }
        }
    }

    fn write(p: &std::path::Path, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn read(p: &std::path::Path) -> String {
        std::fs::read_to_string(p).unwrap_or_else(|e| format!("({e})"))
    }

    #[test]
    fn a_folder_goes_up_and_comes_back() {
        let Some(s) = server() else { return };
        let (here, there, back) = (Dir::new("j-here"), Dir::new("j-there"), Dir::new("j-back"));
        write(&here.local.join(r"tree\a.txt"), "one");
        write(&here.local.join(r"tree\sub\папка.txt"), "two");
        std::fs::create_dir(here.local.join(r"tree\empty")).unwrap();
        write(&here.local.join("single.txt"), "three");
        let up = job(
            &s,
            Kind::Copy,
            vec![
                wp(&here.local.join("tree")),
                wp(&here.local.join("single.txt")),
            ],
            Target::Into(at(&there, "new")),
            ConflictAnswer::Cancel,
        );
        assert_eq!((up.state, up.files_copied), (JobState::Done, 3), "{up:?}");
        let t = there.local.join("new");
        assert_eq!(read(&t.join(r"tree\a.txt")), "one");
        assert_eq!(read(&t.join(r"tree\sub\папка.txt")), "two");
        assert!(t.join(r"tree\empty").is_dir());
        let names: Vec<_> = std::fs::read_dir(&t).unwrap().collect();
        assert_eq!(names.len(), 2, "no temporary file is left");

        let down = job(
            &s,
            Kind::Copy,
            vec![at(&there, "new/tree")],
            Target::Into(wp(&back.local)),
            ConflictAnswer::Cancel,
        );
        assert_eq!(
            (down.state, down.files_copied),
            (JobState::Done, 2),
            "{down:?}"
        );
        assert_eq!(read(&back.local.join(r"tree\sub\папка.txt")), "two");
        let time = |p: &std::path::Path| std::fs::metadata(p).unwrap().modified().unwrap();
        let (a, b) = (
            time(&here.local.join(r"tree\a.txt")),
            time(&back.local.join(r"tree\a.txt")),
        );
        let apart = a.max(b).duration_since(a.min(b)).unwrap();
        assert!(apart.as_secs() <= 1, "times are kept: {apart:?}");
    }

    #[test]
    fn what_is_there_is_asked_about() {
        let Some(s) = server() else { return };
        let (here, there) = (Dir::new("c-here"), Dir::new("c-there"));
        write(&here.local.join("f.txt"), "new");
        write(&there.local.join("f.txt"), "old");
        let up = |answer| {
            job(
                &s,
                Kind::Copy,
                vec![wp(&here.local.join("f.txt"))],
                Target::Into(at(&there, "")),
                answer,
            )
        };
        let r = up(ConflictAnswer::Skip);
        assert_eq!((r.files_copied, r.skipped.len()), (0, 1));
        assert_eq!(read(&there.local.join("f.txt")), "old");
        assert_eq!(up(ConflictAnswer::Rename).files_copied, 1);
        assert_eq!(read(&there.local.join("f (2).txt")), "new");
        assert_eq!(up(ConflictAnswer::Cancel).state, JobState::Cancelled);
        assert_eq!(read(&there.local.join("f.txt")), "old");
        assert_eq!(up(ConflictAnswer::Overwrite).files_copied, 1);
        assert_eq!(read(&there.local.join("f.txt")), "new");
        // And the other way.
        write(&there.local.join("f.txt"), "newer");
        let down = job(
            &s,
            Kind::Copy,
            vec![at(&there, "f.txt")],
            Target::Into(wp(&here.local)),
            ConflictAnswer::Overwrite,
        );
        assert_eq!(down.files_copied, 1);
        assert_eq!(read(&here.local.join("f.txt")), "newer");
        assert_eq!(std::fs::read_dir(&here.local).unwrap().count(), 1);
    }

    #[test]
    fn a_move_takes_its_sources_along() {
        let Some(s) = server() else { return };
        let (here, there) = (Dir::new("m-here"), Dir::new("m-there"));
        write(&here.local.join(r"tree\a.txt"), "one");
        let up = job(
            &s,
            Kind::Move,
            vec![wp(&here.local.join("tree"))],
            Target::Into(at(&there, "")),
            ConflictAnswer::Cancel,
        );
        assert_eq!(up.files_copied, 1, "{up:?}");
        assert!(!here.local.join("tree").exists());
        assert_eq!(read(&there.local.join(r"tree\a.txt")), "one");
        // Within the server, under another name.
        let mv = job(
            &s,
            Kind::Move,
            vec![at(&there, "tree")],
            Target::As(at(&there, "other")),
            ConflictAnswer::Cancel,
        );
        assert_eq!(mv.state, JobState::Done);
        assert!(!there.local.join("tree").exists());
        // And into a folder of that name that is there: what is in both is asked about.
        write(&there.local.join(r"x\other\a.txt"), "old");
        write(&there.local.join(r"x\other\b.txt"), "keep");
        let mv = job(
            &s,
            Kind::Move,
            vec![at(&there, "other")],
            Target::Into(at(&there, "x")),
            ConflictAnswer::Overwrite,
        );
        assert_eq!(mv.files_copied, 1, "{mv:?}");
        assert_eq!(read(&there.local.join(r"x\other\a.txt")), "one");
        assert_eq!(read(&there.local.join(r"x\other\b.txt")), "keep");
        assert!(!there.local.join("other").exists());
        // Down.
        let down = job(
            &s,
            Kind::Move,
            vec![at(&there, "x")],
            Target::Into(wp(&here.local)),
            ConflictAnswer::Cancel,
        );
        assert_eq!(down.files_copied, 2, "{down:?}");
        assert!(!there.local.join("x").exists());
        assert_eq!(read(&here.local.join(r"x\other\b.txt")), "keep");
    }

    #[test]
    fn copying_within_the_server() {
        let Some(s) = server() else { return };
        let d = Dir::new("w");
        write(&d.local.join("a.txt"), "one");
        let cp = job(
            &s,
            Kind::Copy,
            vec![at(&d, "a.txt")],
            Target::Into(at(&d, "sub")),
            ConflictAnswer::Cancel,
        );
        assert_eq!(cp.files_copied, 1, "{cp:?}");
        assert_eq!(read(&d.local.join(r"sub\a.txt")), "one");
        assert_eq!(read(&d.local.join("a.txt")), "one");
        let same = job(
            &s,
            Kind::Copy,
            vec![at(&d, "a.txt")],
            Target::As(at(&d, "a.txt")),
            ConflictAnswer::Overwrite,
        );
        assert_eq!(same.failed.len(), 1);
        assert_eq!(read(&d.local.join("a.txt")), "one", "it is not emptied");
    }

    #[test]
    fn a_source_that_is_gone_is_told() {
        let Some(s) = server() else { return };
        let (there, here) = (Dir::new("g-there"), Dir::new("g-here"));
        let r = job(
            &s,
            Kind::Copy,
            vec![at(&there, "none.txt")],
            Target::Into(wp(&here.local)),
            ConflictAnswer::Cancel,
        );
        assert_eq!(r.failed.len(), 1);
        assert_eq!(r.failed[0].1, E_NOT_FOUND);
    }

    #[test]
    fn times_convert() {
        assert_eq!(to_ticks(0), 0);
        assert_eq!(to_unix(to_ticks(1_700_000_000)), 1_700_000_000);
        assert_eq!(to_unix(0), 0);
        assert_eq!(to_unix(u64::MAX), u32::MAX);
    }
}
