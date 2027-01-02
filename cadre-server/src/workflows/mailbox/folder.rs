use super::*;
use rustix::fs::{AtFlags, Mode, OFlags, linkat, mkdirat, open, openat, unlinkat};
use rustix::io::Errno;
use std::{
    fs::File,
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

pub(super) struct Folder {
    dir: File,
    path: PathBuf,
    check: Option<String>,
}

impl Folder {
    fn directory(db: &Connection, id: &str, create: bool) -> Result<(File, PathBuf)> {
        let uuid =
            Uuid::parse_str(id.strip_prefix("folder-").context("Invalid inbox")?)?.to_string();
        let root = Path::new(db.path().context("Missing server home")?)
            .parent()
            .context("Missing server home")?
            .join("agent-inboxes");
        if create {
            match rustix::fs::mkdir(&root, Mode::RWXU) {
                Ok(()) | Err(Errno::EXIST) => (),
                Err(e) => return Err(e.into()),
            }
        }
        let parent = open(&root, DIRECTORY, Mode::empty())?;
        if create {
            mkdirat(&parent, &uuid, Mode::RWXU)?;
        }
        let dir = File::from(openat(parent, &uuid, DIRECTORY, Mode::empty())?);
        let meta = dir.metadata()?;
        ensure!(
            meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o077 == 0,
            "Expected a private inbox folder"
        );
        Ok((dir, root.join(uuid)))
    }

    pub(super) fn create(db: &Connection, agent: &str) -> Result<()> {
        let id = format!("folder-{}", Uuid::new_v4());
        let tx = db.unchecked_transaction()?;
        // Folder generations cannot match a SHA-256 key digest.
        let added = tx.execute(
            "INSERT OR IGNORE INTO cadre_agent_mailboxes(agent,digest,generation) VALUES(?1,?2,?2)",
            params![agent, id],
        )?;
        ensure!(added == 1, "Disconnect the current client first");
        let (dir, path) = Self::directory(db, &id, true)?;
        let meta = dir.metadata()?;
        let code = Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO cadre_agent_folders(agent,device,inode,challenge) VALUES(?1,?2,?3,?4)",
            params![agent, meta.dev() as i64, meta.ino() as i64, code],
        )?;
        Self {
            dir,
            path,
            check: None,
        }
        .publish("check.txt", &code)?;
        tx.commit()?;
        Ok(())
    }

    fn open(db: &Connection, id: &str) -> Result<Self> {
        let (device, inode, check): (i64, i64, Option<String>) = db.query_row(
            "SELECT device,inode,challenge FROM cadre_agent_folders
             JOIN cadre_agent_mailboxes USING(agent) WHERE generation=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let (dir, path) = Self::directory(db, id, false)?;
        let meta = dir.metadata()?;
        ensure!(
            meta.dev() as i64 == device && meta.ino() as i64 == inode,
            "Inbox folder was replaced"
        );
        Ok(Self { dir, path, check })
    }

    pub(super) fn status(db: &Connection, agent: &str, id: &str, verify: bool) -> Result<Value> {
        let mut folder = match Self::open(db, id) {
            Ok(folder) => folder,
            Err(_) => return Ok(json!({"generation":id,"verified":false})),
        };
        if verify
            && let Some(code) = &folder.check
            && folder
                .read("ready.txt")?
                .is_some_and(|text| text.trim() == code)
        {
            db.execute(
                "UPDATE cadre_agent_folders SET challenge=NULL WHERE agent=?1",
                [agent],
            )?;
            folder.check = None;
            folder.remove("check.txt");
            folder.remove("ready.txt");
        }
        Ok(json!({"generation":id,"path":folder.path,"verified":folder.check.is_none()}))
    }

    fn read(&self, name: &str) -> Result<Option<String>> {
        let fd = match openat(
            &self.dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let file = File::from(fd);
        let meta = file.metadata()?;
        ensure!(
            meta.is_file()
                && meta.nlink() == 1
                && meta.uid() == rustix::process::geteuid().as_raw(),
            "Invalid inbox file"
        );
        let mut data = Vec::new();
        file.take(33001).read_to_end(&mut data)?;
        ensure!(data.len() <= 33000, "Reply too long");
        Ok(String::from_utf8(data).ok())
    }

    fn remove(&self, name: &str) {
        let _ = unlinkat(&self.dir, name, AtFlags::empty());
    }

    fn publish(&self, name: &str, text: &str) -> Result<()> {
        let temp = format!(".{}.tmp", Uuid::new_v4());
        let mut file = File::from(openat(
            &self.dir,
            &temp,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        // Publish the entire request at once without replacing a client-created file.
        let result = (|| -> Result<()> {
            file.write_all(text.as_bytes())?;
            linkat(&self.dir, &temp, &self.dir, name, AtFlags::empty())?;
            Ok(())
        })();
        self.remove(&temp);
        result
    }

    pub(super) fn exchange(
        db: &Connection,
        state: &Value,
        step: &Value,
        node: &definition::Node,
    ) -> Result<Option<String>> {
        let folder = Self::open(db, required(&step["mailbox"], "generation")?)?;
        ensure!(folder.check.is_none(), "Check the inbox connection first");
        let id = Uuid::parse_str(required(step, "messageId")?)?;
        let request = format!("request-{id}.txt");
        match rustix::fs::statat(&folder.dir, &request, AtFlags::SYMLINK_NOFOLLOW) {
            Err(Errno::NOENT) => {
                let mut turn = state.clone();
                turn["input"] = json!([]);
                folder.publish(&request, &engine::rendered(&turn, node))?;
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
            Ok(meta) => ensure!(
                rustix::fs::FileType::from_raw_mode(meta.st_mode)
                    == rustix::fs::FileType::RegularFile,
                "Invalid inbox request"
            ),
        }
        let Some(answer) = folder.read(&format!("reply-{id}.txt"))? else {
            return Ok(None);
        };
        let Some((text, end)) = answer.trim_end().rsplit_once('\n') else {
            return Ok(None);
        };
        if end != format!("END {id}") {
            return Ok(None);
        }
        Ok(Some(valid_reply(text)?.to_owned()))
    }

    fn clear(&self, id: Uuid) {
        self.remove(&format!("request-{id}.txt"));
        self.remove(&format!("reply-{id}.txt"));
    }

    pub(super) fn cleanup(db: &Connection, step: &Value) {
        if let Some(generation) = step["mailbox"]["generation"]
            .as_str()
            .filter(|s| s.starts_with("folder-"))
            && let Ok(folder) = Self::open(db, generation)
            && let Some(id) = step["messageId"]
                .as_str()
                .and_then(|id| Uuid::parse_str(id).ok())
        {
            folder.clear(id);
        }
    }

    pub(super) fn disconnect(db: &Connection, id: &str) {
        let Ok(folder) = Self::open(db, id) else {
            return;
        };
        if folder.check.is_some() {
            folder.remove("check.txt");
            folder.remove("ready.txt");
        }
        let Ok(mut query) = db.prepare(
            "SELECT json_extract(j.value,'$.messageId')
             FROM cadre_agent_runs r, json_each(r.state,'$.steps') j
             WHERE r.status IN ('running','paused')
               AND json_extract(j.value,'$.status')='running'
               AND json_extract(j.value,'$.mailbox.generation')=?1",
        ) else {
            return;
        };
        if let Ok(ids) = query.query_map([id], |r| r.get::<_, String>(0)) {
            for id in ids.flatten().filter_map(|s| Uuid::parse_str(&s).ok()) {
                folder.clear(id);
            }
        }
    }
}
