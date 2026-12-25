//! Only renewable, device-key-bound sessions survive a restart. Tickets, bearer
//! credentials and session signing keys never enter the database.
use super::*;
use anyhow::{Context, ensure};
use rusqlite::{Connection, OpenFlags, params};
use std::path::Path;

pub(in crate::auth) struct Database {
    db: Connection,
    origin: String,
}

impl Database {
    fn open(dir: &Path, origin: &str) -> anyhow::Result<Self> {
        let path = dir.join("paired-sessions.sqlite");
        if !path.try_exists()? {
            tempfile::NamedTempFile::new_in(dir)?.persist_noclobber(&path)?;
        }
        let meta = path.symlink_metadata()?;
        ensure!(meta.is_file(), "Expected a regular session database");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(
                meta.nlink() == 1 && meta.mode() & 0o077 == 0,
                "Unsafe session database permissions"
            );
        }
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.execute_batch("PRAGMA trusted_schema=OFF;
            PRAGMA journal_mode=WAL;
            PRAGMA synchronous=FULL;
            CREATE TABLE IF NOT EXISTS sessions(
                id TEXT PRIMARY KEY, origin TEXT NOT NULL, proof_key BLOB NOT NULL, scopes TEXT NOT NULL,
                issued_ms INTEGER NOT NULL, expires_ms INTEGER NOT NULL, client_json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS proofs(digest BLOB PRIMARY KEY, until_s INTEGER NOT NULL) WITHOUT ROWID;")?;
        Ok(Self {
            db,
            origin: origin.to_owned(),
        })
    }
    pub fn expire(&self) -> rusqlite::Result<()> {
        let now = Utc::now();
        self.db
            .execute("DELETE FROM proofs WHERE until_s < ?1", [now.timestamp()])?;
        self.db.execute(
            "DELETE FROM sessions WHERE expires_ms <= ?1",
            [now.timestamp_millis()],
        )?;
        Ok(())
    }
    pub fn record(&self, proof: &Proof) -> rusqlite::Result<()> {
        self.db.execute(
            "INSERT INTO proofs VALUES(?1,?2)",
            params![proof.replay, proof.until],
        )?;
        Ok(())
    }
    pub fn save(&self, s: &Session) -> rusqlite::Result<()> {
        if let Some(b) = s.bound.as_ref().filter(|b| b.renewable) {
            self.db.execute(
                "INSERT INTO sessions VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![
                    s.id.to_string(),
                    self.origin,
                    b.key,
                    s.permissions.scopes().join(" "),
                    s.issued_at.timestamp_millis(),
                    s.access.expires.timestamp_millis(),
                    s.client.to_string()
                ],
            )?;
        }
        Ok(())
    }
    pub fn extend(&self, id: Uuid, expires: DateTime<Utc>) -> rusqlite::Result<()> {
        if self.db.execute(
            "UPDATE sessions SET expires_ms=?1 WHERE id=?2 AND origin=?3",
            params![expires.timestamp_millis(), id.to_string(), self.origin],
        )? != 1
        {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        Ok(())
    }
    pub fn revoke(&self, id: Uuid, others: bool) -> rusqlite::Result<()> {
        let query = if others {
            "DELETE FROM sessions WHERE id<>?1 AND origin=?2"
        } else {
            "DELETE FROM sessions WHERE id=?1 AND origin=?2"
        };
        self.db
            .execute(query, params![id.to_string(), self.origin])?;
        Ok(())
    }
}

pub fn restore(app: &App, dir: &Path, desktop: bool) -> anyhow::Result<()> {
    // Desktop pairing follows this workspace across DHCP, port and tailnet changes.
    let identity = if desktop {
        format!(
            "desktop:{}",
            app.config["environment"]["environmentId"]
                .as_str()
                .context("Missing environment ID")?
        )
    } else {
        oauth::issuer(app).to_owned()
    };
    load(&app.auth, dir, &identity, available(app))
}

fn load(auth: &Auth, dir: &Path, origin: &str, allowed: Permissions) -> anyhow::Result<()> {
    let store = Database::open(dir, origin)?;
    let mut state = auth
        .state
        .lock()
        .map_err(|_| anyhow::anyhow!("Session state unavailable"))?;
    store.expire()?;
    {
        let mut stmt = store
            .db
            .prepare("SELECT digest,until_s FROM proofs LIMIT 65537")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            ensure!(state.replays.seen.len() < 65536, "Too many active proofs");
            state.replays.seen.insert(row.get(0)?, row.get(1)?);
        }
    }
    let mut invalid = vec![];
    {
        let mut stmt=store.db.prepare(
            "SELECT id,proof_key,scopes,issued_ms,expires_ms,client_json FROM sessions WHERE origin=?1 LIMIT 128"
        )?;
        let mut rows = stmt.query([&store.origin])?;
        while let Some(row) = rows.next()? {
            let id = Uuid::parse_str(&row.get::<_, String>(0)?)?;
            let Some(permissions) = allowed.grant(Some(&row.get::<_, String>(2)?)) else {
                invalid.push(id);
                continue;
            };
            ensure!(state.sessions.len() < 127, "Too many paired sessions");
            let issued_at = DateTime::from_timestamp_millis(row.get(3)?)
                .context("Invalid session creation date")?;
            let expires = DateTime::from_timestamp_millis(row.get(4)?)
                .context("Invalid session expiration")?;
            state.sessions.push(Session {
                client: serde_json::from_str(&row.get::<_, String>(5)?)?,
                id,
                issued_at,
                permissions,
                bound: Some(Binding::new(auth, id, row.get(1)?, true)),
                access: Credential {
                    token: random_token(),
                    expires,
                },
                mcp: None,
                browser: false,
                tickets: vec![],
                media_tickets: vec![],
                alive: watch::channel(()).0,
                last_connected: None,
                connections: 0,
            });
        }
    }
    for id in invalid {
        store.revoke(id, false)?;
    }
    state.replays.store = Some(store);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paired_keys_renew_expired_tokens_but_cannot_replay_or_revive_a_revoked_session()
    -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().canonicalize()?;
        let key = random_token();
        let origin = "https://workspace.example";
        let scopes = Permissions::default();
        let create = || Auth::new(random_token(), None, 443, true, key.clone());
        let proof = |id| Proof {
            thumbprint: String::new(),
            key: [7; 32],
            replay: [id; 32],
            until: Utc::now().timestamp() + 300,
        };
        let (expired, session_id) = {
            let auth = create();
            load(&auth, &dir, origin, scopes)?;
            let code = {
                let mut state = auth.state.lock().unwrap();
                assert_eq!(
                    access::issue(&mut state, scopes, json!({})).status(),
                    StatusCode::OK
                );
                state.pairs[0].credential.token.clone()
            };
            let token = auth
                .issue(
                    &code,
                    scopes,
                    None,
                    Some(json!({"deviceType":"tablet"})),
                    Some(proof(1)),
                    &HeaderMap::new(),
                )
                .unwrap();
            let mut state = auth.state.lock().unwrap();
            let session = authorize(
                &mut state,
                token["access_token"].as_str().unwrap(),
                proof(2),
                false,
            )
            .unwrap();
            let old = issued(session, Utc::now() - TimeDelta::hours(2));
            (old["access_token"].as_str().unwrap().to_owned(), session.id)
        };
        {
            let auth = create();
            load(&auth, &dir, origin, scopes)?;
            let mut state = auth.state.lock().unwrap();
            assert!(authorize(&mut state, &expired, proof(2), true).is_err());
            assert!(authorize(&mut state, &expired, proof(3), false).is_err());
            let mut other = proof(4);
            other.key = [8; 32];
            assert!(authorize(&mut state, &expired, other, true).is_err());
            let s = authorize(&mut state, &expired, proof(5), true).unwrap();
            assert_eq!(s.id, session_id);
            assert_eq!(s.client["deviceType"], "tablet");
            state
                .replays
                .store
                .as_ref()
                .unwrap()
                .revoke(session_id, false)?;
        }
        let auth = create();
        load(&auth, &dir, origin, scopes)?;
        assert!(authorize(&mut auth.state.lock().unwrap(), &expired, proof(6), true).is_err());
        Ok(())
    }
}
