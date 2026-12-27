use super::*;
use rusqlite::{params, Connection, OptionalExtension, Result};
use std::collections::HashSet;
pub struct Db {
    pub conn: Connection,
    pub thumbs: PathBuf,
}
impl Db {
    pub fn open(dir: &Path) -> Result<Self> {
        let conn = Connection::open(dir.join("library.db"))?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA cache_size=-1024;
 CREATE TABLE IF NOT EXISTS clips(
 id INTEGER PRIMARY KEY AUTOINCREMENT,root TEXT NOT NULL COLLATE NOCASE,
 file_path TEXT UNIQUE NOT NULL COLLATE NOCASE,file_name TEXT NOT NULL,game_name TEXT NOT NULL,
 created_at INTEGER,modified_at INTEGER,size_bytes INTEGER,duration_ms INTEGER,width INTEGER,height INTEGER,fps REAL,
 video_codec TEXT,audio_tracks_json TEXT,is_favorite INTEGER NOT NULL DEFAULT 0,thumb_path TEXT,
 manual INTEGER NOT NULL DEFAULT 0);
 CREATE INDEX IF NOT EXISTS clip_date ON clips(root,created_at);
 CREATE INDEX IF NOT EXISTS clip_game ON clips(root,game_name);
 CREATE INDEX IF NOT EXISTS clip_size ON clips(root,size_bytes);")?;
        Ok(Self {
            conn,
            thumbs: dir.join("thumbs"),
        })
    }
    pub fn upsert(&self, root: &str, c: &Clip) -> Result<()> {
        let old = self
            .conn
            .query_row(
                "SELECT thumb_path FROM clips WHERE file_path=?",
                [&c.file_path],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        self.conn.execute("INSERT INTO clips(root,file_path,file_name,game_name,created_at,modified_at,size_bytes,duration_ms,width,height,fps,video_codec,audio_tracks_json,thumb_path)
 VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(file_path) DO UPDATE SET root=excluded.root,file_name=excluded.file_name,
 game_name=CASE WHEN manual THEN clips.game_name ELSE excluded.game_name END,created_at=excluded.created_at,
 modified_at=excluded.modified_at,size_bytes=excluded.size_bytes,duration_ms=excluded.duration_ms,width=excluded.width,height=excluded.height,
 fps=excluded.fps,video_codec=excluded.video_codec,audio_tracks_json=excluded.audio_tracks_json,thumb_path=excluded.thumb_path",
 params![root,c.file_path,c.file_name,c.game_name,c.created_at,c.modified_at,c.size_bytes,c.duration_ms,c.width,c.height,c.fps,c.video_codec,serde_json::to_string(&c.audio).unwrap(),c.thumb_path])?;
        if let Some(old) = old.filter(|v| *v != c.thumb_path) {
            self.unlink(&old)
        }
        Ok(())
    }
    fn unlink(&self, file: &str) {
        let p = Path::new(file);
        if p.parent() == Some(self.thumbs.as_path()) && p.extension().is_some_and(|x| x == "webp") {
            let _ = fs::remove_file(p);
        }
    }
    pub fn sweep(&self) -> Result<()> {
        let mut query = self.conn.prepare("SELECT thumb_path FROM clips")?;
        let keep = query
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<HashSet<_>>>()?;
        if let Ok(entries) = fs::read_dir(&self.thumbs) {
            for f in entries.flatten() {
                let name = f.path();
                let s = name.to_string_lossy();
                if !keep.contains(s.as_ref()) {
                    self.unlink(&s)
                }
            }
        }
        Ok(())
    }
    pub fn remove(&self, root: &str, p: &str) -> Result<usize> {
        let mut stmt=self.conn.prepare("DELETE FROM clips WHERE root=?1 AND (file_path=?2 OR substr(file_path,1,length(?2)+1)=?2||char(92) COLLATE NOCASE) RETURNING thumb_path")?;
        let paths = stmt
            .query_map([root, p], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>>>()?;
        for file in &paths {
            self.unlink(file)
        }
        Ok(paths.len())
    }
    pub fn prune(&self, root: &str) -> Result<()> {
        let mut stmt = self
            .conn
            .prepare("SELECT file_path FROM clips WHERE root=?")?;
        let paths = stmt
            .query_map([root], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>>>()?;
        for path in paths {
            if matches!(Path::new(&path).try_exists(), Ok(false)) {
                self.remove(root, &path)?;
            }
        }
        Ok(())
    }
    pub fn current(&self, root: &str, p: &str, m: &fs::Metadata) -> bool {
        self.conn.query_row("SELECT thumb_path FROM clips WHERE root=? AND file_path=? AND size_bytes=? AND modified_at=? AND width>0",params![root,p,m.len(),media::stamp(m.modified())],|r|r.get::<_,String>(0)).is_ok_and(|s|Path::new(&s).is_file())
    }
    pub fn path(&self, root: &str, id: i64) -> Result<(String, String, String)> {
        self.conn.query_row(
            "SELECT file_path,audio_tracks_json,thumb_path FROM clips WHERE root=? AND id=?",
            params![root, id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
    }
    pub fn edit(&self, root: &str, id: i64, tag: Option<&str>) -> Result<usize> {
        if let Some(tag) = tag {
            self.conn.execute(
                "UPDATE clips SET manual=1,game_name=? WHERE root=? AND id=?",
                params![tag, root, id],
            )
        } else {
            self.conn.execute(
                "UPDATE clips SET is_favorite=NOT is_favorite WHERE root=? AND id=?",
                params![root, id],
            )
        }
    }
    pub fn list(&self, root: &str, f: &Filter) -> Result<Page> {
        let order = match f.sort.as_str() {
            "old" => "created_at ASC",
            "large" => "size_bytes DESC",
            "small" => "size_bytes ASC",
            _ => "created_at DESC",
        };
        let sql="FROM clips WHERE root=?1 AND (instr(lower(file_name),lower(?2)) OR instr(lower(game_name),lower(?2)))";
        let mut stmt=self.conn.prepare(&format!("SELECT game_name,count(*),sum(is_favorite) {sql} GROUP BY game_name ORDER BY game_name COLLATE NOCASE"))?;
        let groups = stmt
            .query_map([root, &f.search], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<Vec<(String, usize, usize)>>>()?;
        let total = groups
            .iter()
            .filter(|g| f.game.as_ref().is_none_or(|s| s == &g.0))
            .map(|g| if f.favorite { g.2 } else { g.1 })
            .sum();
        let mut stmt=self.conn.prepare(&format!("SELECT id,file_path,file_name,game_name,created_at,modified_at,size_bytes,duration_ms,width,height,fps,video_codec,audio_tracks_json,is_favorite,thumb_path {sql} AND (?3 IS NULL OR game_name=?3) AND (?4=0 OR is_favorite) ORDER BY {order},id DESC LIMIT 180 OFFSET ?5"))?;
        let clips = stmt
            .query_map(params![root, f.search, f.game, f.favorite, f.offset], |r| {
                Ok(Clip {
                    id: r.get(0)?,
                    file_path: r.get(1)?,
                    file_name: r.get(2)?,
                    game_name: r.get(3)?,
                    created_at: r.get(4)?,
                    modified_at: r.get(5)?,
                    size_bytes: r.get(6)?,
                    duration_ms: r.get(7)?,
                    width: r.get(8)?,
                    height: r.get(9)?,
                    fps: r.get(10)?,
                    video_codec: r.get(11)?,
                    audio: serde_json::from_str(&r.get::<_, String>(12)?).unwrap_or_default(),
                    is_favorite: r.get(13)?,
                    thumb_path: r.get(14)?,
                })
            })?
            .collect::<Result<Vec<_>>>()?;
        Ok(Page {
            groups,
            total,
            clips,
        })
    }
}
#[test]
fn wal_crud_and_thumbnails() {
    let dir = std::env::temp_dir().join(format!("vrm-db-{}", std::process::id()));
    fs::create_dir_all(dir.join("thumbs")).unwrap();
    let db = Db::open(&dir).unwrap();
    assert_eq!(
        db.conn
            .query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "wal"
    );
    let thumb = db.thumbs.join("clip.webp");
    let orphan = db.thumbs.join("orphan.webp");
    for p in [&thumb, &orphan] {
        fs::write(p, b"abc").unwrap()
    }
    for i in 1..=2 {
        db.upsert(
            "root",
            &Clip {
                file_path: format!("p{i}"),
                file_name: format!("clip{i}"),
                game_name: "Game".into(),
                size_bytes: i,
                created_at: i as i64,
                thumb_path: if i == 1 {
                    thumb.display().to_string()
                } else {
                    String::new()
                },
                ..Default::default()
            },
        )
        .unwrap()
    }
    db.sweep().unwrap();
    assert!(thumb.exists() && !orphan.exists());
    let mut f = Filter::default();
    for (sort, expected) in [("new", 2), ("old", 1), ("large", 2), ("small", 1)] {
        f.sort = sort.into();
        assert_eq!(db.list("root", &f).unwrap().clips[0].id, expected)
    }
    db.edit("root", 1, None).unwrap();
    db.edit("root", 1, Some("Custom")).unwrap();
    let mut clip = db.list("root", &f).unwrap().clips.remove(0);
    clip.game_name = "Repeated".into();
    db.upsert("root", &clip).unwrap();
    f.favorite = true;
    f.search = "cLiP".into();
    f.game = Some("Custom".into());
    assert_eq!(db.list("root", &f).unwrap().total, 1);
    db.remove("root", "p1").unwrap();
    assert!(!thumb.exists());
    assert_eq!(db.list("root", &f).unwrap().total, 0);
    drop(db);
    fs::remove_dir_all(dir).unwrap()
}
