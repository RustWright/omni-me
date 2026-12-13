//! The off-box backup: blobs hourly, a database export and the config nightly, through rclone's
//! crypt layer to an S3-compatible bucket. Design and rationale: `docs/src/backup.md`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use rand::seq::SliceRandom;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::db::{Database, queries};
use crate::jobs::runs::{RunObserver, RunOutcome, RunRecord, RunStore, bounded_detail};

pub const JOB: &str = crate::jobs::BACKUP;
pub const SUBJECT_BLOBS: &str = "blobs";
pub const SUBJECT_NIGHTLY: &str = "nightly";
pub const TICK: Duration = Duration::from_secs(3600);

/// Exports and config copies older than this are pruned. Above the 7-day lock on their prefixes.
const KEEP: &str = "30d";
/// The free tier is 10 GB-month of storage; past this the run asks for attention.
const WARN_BYTES: u64 = 8 * 1024 * 1024 * 1024;
/// Blobs downloaded and re-hashed each night, so the backup is proven readable, not assumed.
const RESTORE_SAMPLE: usize = 3;
/// A database export under this fraction of the last accepted one is held as suspicious.
const MIN_EXPORT_RATIO: f64 = 0.5;
/// How far back the nightly runs are read for tonight's upload and the accepted reference.
const HISTORY_DAYS: i64 = 45;
/// The count a held export's run carries, so it never becomes the reference itself.
const HELD: &str = "export_held_against";

const SECRET_KEYS: [&str; 5] = [
    "backup_endpoint",
    "backup_access_key_id",
    "backup_secret_access_key",
    "backup_bucket",
    "backup_key",
];

/// Where the backup goes and how it is encrypted, from the `backup_*` secrets.
#[derive(Clone)]
pub struct BackupConfig {
    endpoint: String,
    access_key_id: String,
    secret_access_key: String,
    bucket: String,
    /// `""` on live, `"dev/"` on dev: dev's objects sit outside the bucket's lock rules.
    prefix: String,
    key: String,
}

impl BackupConfig {
    /// `None` when no `backup_*` secret is set. Some but not all is an error naming the missing ones,
    /// so a half-provisioned box says so instead of silently backing nothing up.
    pub fn from_secrets(secrets: &HashMap<String, String>) -> Result<Option<Self>, String> {
        let get = |k: &str| {
            secrets
                .get(k)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let missing: Vec<&str> = SECRET_KEYS
            .iter()
            .copied()
            .filter(|k| get(k).is_none())
            .collect();
        if missing.len() == SECRET_KEYS.len() {
            return Ok(None);
        }
        if !missing.is_empty() {
            return Err(format!(
                "backup secrets incomplete, missing: {}",
                missing.join(", ")
            ));
        }
        let prefix = get("backup_prefix").unwrap_or_default();
        if prefix.starts_with('/') || (!prefix.is_empty() && !prefix.ends_with('/')) {
            return Err(format!(
                "backup_prefix must be empty or end in '/', got {prefix:?}"
            ));
        }
        let endpoint = get("backup_endpoint").expect("checked above");
        if !endpoint.starts_with("https://") {
            return Err("backup_endpoint must be an https:// address".into());
        }
        Ok(Some(Self {
            endpoint,
            access_key_id: get("backup_access_key_id").expect("checked above"),
            secret_access_key: get("backup_secret_access_key").expect("checked above"),
            bucket: get("backup_bucket").expect("checked above"),
            prefix,
            key: get("backup_key").expect("checked above"),
        }))
    }

    fn root(&self) -> String {
        format!("r2:{}/{}", self.bucket, self.prefix)
    }
}

/// The paths a run reads and writes. Staging must be on the data volume: a database export
/// can be larger than the container's own filesystem allows.
pub struct BackupPaths {
    pub blob_dir: PathBuf,
    pub staging: PathBuf,
    /// Files and directories copied into `config/` nightly.
    pub config: Vec<PathBuf>,
}

/// What the blob pass asks of the bucket: rclone in production, a fake in tests, since the
/// pass decides which off-box copies are deleted.
#[async_trait::async_trait]
trait Remote: Send + Sync {
    async fn run(&self, args: &[&str]) -> Result<String, String>;
}

#[async_trait::async_trait]
impl Remote for Rclone {
    async fn run(&self, args: &[&str]) -> Result<String, String> {
        Rclone::run(self, args).await
    }
}

/// rclone configured entirely through its environment, so no secret is written to disk or argv.
struct Rclone {
    env: Vec<(String, String)>,
}

impl Rclone {
    async fn new(cfg: &BackupConfig) -> Result<Self, String> {
        let base = Self { env: base_env() };
        let obscured = base.run_stdin(&["obscure", "-"], &cfg.key).await?;
        let obscured = obscured.trim().to_string();
        if obscured.is_empty() {
            return Err("rclone obscure returned nothing".into());
        }
        let mut env = base_env();
        let mut set = |k: &str, v: &str| env.push((format!("RCLONE_CONFIG_{k}"), v.to_string()));
        set("R2_TYPE", "s3");
        set("R2_PROVIDER", "Cloudflare");
        set("R2_ENDPOINT", &cfg.endpoint);
        set("R2_ACCESS_KEY_ID", &cfg.access_key_id);
        set("R2_SECRET_ACCESS_KEY", &cfg.secret_access_key);
        set("R2_REGION", "auto");
        set("R2_ACL", "private");
        // An Object Read & Write token cannot check or create buckets (rclone's R2 notes).
        set("R2_NO_CHECK_BUCKET", "true");
        // One crypt remote per prefix, so the prefix stays plaintext and the lock rules match it.
        for (name, dir) in [("BLOBS", "blobs"), ("DB", "db"), ("CONFIG", "config")] {
            set(&format!("{name}_TYPE"), "crypt");
            set(&format!("{name}_REMOTE"), &format!("{}{dir}", cfg.root()));
            set(&format!("{name}_PASSWORD"), &obscured);
        }
        Ok(Self { env })
    }

    async fn run(&self, args: &[&str]) -> Result<String, String> {
        self.exec(args, None).await
    }

    async fn run_stdin(&self, args: &[&str], input: &str) -> Result<String, String> {
        self.exec(args, Some(input)).await
    }

    async fn exec(&self, args: &[&str], input: Option<&str>) -> Result<String, String> {
        let mut cmd = Command::new("rclone");
        cmd.args(args)
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("rclone {}: could not start: {e}", args[0]))?;
        if let (Some(text), Some(mut stdin)) = (input, child.stdin.take()) {
            stdin
                .write_all(format!("{text}\n").as_bytes())
                .await
                .map_err(|e| format!("rclone {}: stdin: {e}", args[0]))?;
        }
        let out = tokio::time::timeout(Duration::from_secs(1800), child.wait_with_output())
            .await
            .map_err(|_| format!("rclone {} exceeded 30 min and was killed", args[0]))?
            .map_err(|e| format!("rclone {}: {e}", args[0]))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!(
                "rclone {} exited {}: {}",
                args[0],
                out.status,
                stderr.trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

/// What rclone may see of the server's environment: only what it needs to run.
fn base_env() -> Vec<(String, String)> {
    ["PATH", "HOME", "TZ"]
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect()
}

fn is_blob_name(name: &str) -> bool {
    name.len() == 64
        && name
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The hashes among `candidates` that left on purpose: every document holding them was purged
/// and nothing else references them. Only these may leave the backup.
async fn purged(db: &Database, candidates: &[String]) -> Result<BTreeSet<String>, String> {
    if candidates.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut resp = db
        .query("SELECT VALUE sha256 FROM documents WHERE sha256 IN $hs AND purged = true")
        .bind(("hs", candidates.to_vec()))
        .await
        .map_err(|e| format!("purged blobs query: {e}"))?;
    let hit: Vec<String> = resp
        .take(0)
        .map_err(|e| format!("purged blobs query: {e}"))?;
    let hit: Vec<String> = hit
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let still = queries::blob_reference_counts(db, &hit)
        .await
        .map_err(|e| format!("blob references: {e}"))?;
    Ok(hit
        .into_iter()
        .filter(|h| still.get(h).copied().unwrap_or(0) == 0)
        .collect())
}

#[derive(Debug, Default)]
struct BlobPass {
    counts: BTreeMap<String, u64>,
    /// Blobs missing here that were never purged: lost on the server, still in the backup.
    missing: Vec<String>,
    /// Every blob here that the backup now holds, for the nightly restore check.
    backed_up: Vec<String>,
}

/// The blob names the backup holds. An empty or never-written prefix lists as
/// "directory not found" on object stores, which here means nothing is backed up yet.
async fn list_blobs(rc: &dyn Remote) -> Result<BTreeSet<String>, String> {
    let listing = match rc.run(&["lsf", "blobs:", "--files-only"]).await {
        Ok(listing) => listing,
        Err(e) if e.contains("directory not found") => String::new(),
        Err(e) => return Err(e),
    };
    Ok(listing
        .lines()
        .map(str::trim)
        .filter(|l| is_blob_name(l))
        .map(String::from)
        .collect())
}

async fn back_up_blobs(
    rc: &dyn Remote,
    db: &Database,
    paths: &BackupPaths,
) -> Result<BlobPass, String> {
    let mut local = BTreeSet::new();
    let mut dir = tokio::fs::read_dir(&paths.blob_dir)
        .await
        .map_err(|e| format!("read {}: {e}", paths.blob_dir.display()))?;
    while let Some(entry) = dir
        .next_entry()
        .await
        .map_err(|e| format!("read blob dir: {e}"))?
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        // Skips the store's `.tmp-*` files, which are renamed into place once written.
        if is_blob_name(&name) {
            local.insert(name);
        }
    }
    let remote = list_blobs(rc).await?;

    let new: Vec<&String> = local.difference(&remote).collect();
    if !new.is_empty() {
        tokio::fs::create_dir_all(&paths.staging)
            .await
            .map_err(|e| format!("staging dir: {e}"))?;
        let list = paths.staging.join("blobs-to-upload.txt");
        let body: String = new.iter().map(|h| format!("{h}\n")).collect();
        tokio::fs::write(&list, body)
            .await
            .map_err(|e| format!("upload list: {e}"))?;
        let src = paths.blob_dir.to_string_lossy().into_owned();
        let list_arg = list.to_string_lossy().into_owned();
        let args = [
            "copy",
            src.as_str(),
            "blobs:",
            "--files-from-raw",
            list_arg.as_str(),
            "--no-traverse",
        ];
        let result = rc.run(&args).await;
        let _ = tokio::fs::remove_file(&list).await;
        result?;
        // Checked by listing, not by rclone's exit code alone.
        let after = list_blobs(rc).await?;
        let absent = new.iter().filter(|h| !after.contains(h.as_str())).count();
        if absent > 0 {
            return Err(format!(
                "{absent} of {} uploaded blobs are not in the backup",
                new.len()
            ));
        }
    }

    let gone: Vec<String> = remote.difference(&local).cloned().collect();
    let purged = purged(db, &gone).await?;
    let (mut deleted, mut deferred, mut missing) = (0u64, 0u64, Vec::new());
    for h in gone {
        if !purged.contains(&h) {
            missing.push(h);
            continue;
        }
        // Refused while the object is inside its lock period; the next run tries again.
        let target = format!("blobs:{h}");
        match rc.run(&["deletefile", target.as_str()]).await {
            Ok(_) => deleted += 1,
            Err(e) => {
                tracing::info!(blob = %h, error = %e, "backup: purged blob not deleted yet");
                deferred += 1;
            }
        }
    }

    let mut counts = BTreeMap::new();
    counts.insert("local".into(), local.len() as u64);
    counts.insert("in_backup_before".into(), remote.len() as u64);
    counts.insert("uploaded".into(), new.len() as u64);
    counts.insert("deleted_purged".into(), deleted);
    counts.insert("delete_deferred".into(), deferred);
    counts.insert("missing_here".into(), missing.len() as u64);
    Ok(BlobPass {
        counts,
        missing,
        backed_up: local.into_iter().collect(),
    })
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(format!("{:x}", hasher.finalize()))
}

fn gzip(src: &Path, dst: &Path) -> Result<u64, String> {
    use flate2::{Compression, write::GzEncoder};
    let mut input = std::fs::File::open(src).map_err(|e| format!("{}: {e}", src.display()))?;
    let out = std::fs::File::create(dst).map_err(|e| format!("{}: {e}", dst.display()))?;
    let mut enc = GzEncoder::new(out, Compression::default());
    std::io::copy(&mut input, &mut enc).map_err(|e| format!("gzip: {e}"))?;
    enc.finish().map_err(|e| format!("gzip: {e}"))?;
    std::fs::metadata(dst)
        .map(|m| m.len())
        .map_err(|e| format!("gzip: {e}"))
}

/// Copy a file, or a directory tree, under `dst`. A missing source is skipped and reported.
fn copy_into(src: &Path, dst: &Path) -> Result<u64, String> {
    if !src.exists() {
        tracing::warn!(path = %src.display(), "backup: config path missing; skipped");
        return Ok(0);
    }
    let name = src
        .file_name()
        .ok_or_else(|| format!("{} has no name", src.display()))?;
    let target = dst.join(name);
    if src.is_file() {
        std::fs::copy(src, &target).map_err(|e| format!("{}: {e}", src.display()))?;
        return Ok(1);
    }
    std::fs::create_dir_all(&target).map_err(|e| format!("{}: {e}", target.display()))?;
    let mut n = 0;
    for entry in std::fs::read_dir(src).map_err(|e| format!("{}: {e}", src.display()))? {
        let entry = entry.map_err(|e| format!("{}: {e}", src.display()))?;
        n += copy_into(&entry.path(), &target)?;
    }
    Ok(n)
}

/// The deploy settings as the process sees them; the deploy files themselves are not mounted here.
fn env_dump() -> String {
    let mut vars: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| k.starts_with("OMNI_"))
        .collect();
    vars.sort();
    vars.into_iter()
        .map(|(k, v)| format!("{k}={v}\n"))
        .collect()
}

#[derive(Debug, Default)]
struct NightlyPass {
    over_size: Option<u64>,
    /// The accepted export's size, when tonight's came in under half of it unexplained.
    held_against: Option<u64>,
}

/// The last export the nightly pass accepted: its size and when its run ended.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Reference {
    bytes: u64,
    at: chrono::DateTime<Utc>,
}

/// From the nightly runs, newest first: whether one today already uploaded an export (any
/// outcome counts: "done tonight" means an upload happened), and the last accepted export.
///
/// A held run records the size it was held against, so a hold outlasting the window carries
/// itself forward instead of expiring into an accepted shrink.
fn nightly_state(
    runs: &[crate::jobs::runs::RunRecord],
    today: chrono::NaiveDate,
) -> (bool, Option<Reference>) {
    let uploaded = |r: &&crate::jobs::runs::RunRecord| {
        r.subject == SUBJECT_NIGHTLY && r.counts.contains_key("db_export_bytes")
    };
    let done = runs
        .iter()
        .filter(uploaded)
        .any(|r| r.ended_at.date_naive() == today);
    let accepted = runs
        .iter()
        .filter(uploaded)
        .find(|r| !r.counts.contains_key(HELD))
        .map(|r| Reference {
            bytes: r.counts["db_export_bytes"],
            at: r.ended_at,
        });
    let still_held = || {
        runs.iter()
            .filter(uploaded)
            .filter_map(|r| r.counts.get(HELD).map(|&bytes| (bytes, r.ended_at)))
            .next_back()
            .map(|(bytes, at)| Reference { bytes, at })
    };
    (done, accepted.or_else(still_held))
}

/// Whether an export of `bytes` is held against `reference`: under half of it, and no wipe
/// of his since the reference explains the drop.
fn held_against(bytes: u64, reference: Option<Reference>, wiped_since: bool) -> Option<u64> {
    let reference = reference?;
    ((bytes as f64) < reference.bytes as f64 * MIN_EXPORT_RATIO && !wiped_since)
        .then_some(reference.bytes)
}

/// Whether a data wipe was recorded after `at`.
async fn wiped_since(db: &Database, at: chrono::DateTime<Utc>) -> Result<bool, String> {
    let mut resp = db
        .query(
            "SELECT VALUE meta::id(id) FROM events
             WHERE event_type = 'data_wiped' AND timestamp > type::datetime($at) LIMIT 1",
        )
        .bind(("at", at.to_rfc3339()))
        .await
        .map_err(|e| format!("wipe lookup: {e}"))?;
    let ids: Vec<String> = resp.take(0).map_err(|e| format!("wipe lookup: {e}"))?;
    Ok(!ids.is_empty())
}

/// Tonight's pass. `counts` is filled as it goes, so a pass that fails after its upload still
/// records the upload, and the nightly does not run again tonight.
#[allow(clippy::too_many_arguments)]
async fn nightly(
    rc: &Rclone,
    cfg: &BackupConfig,
    db: &Database,
    paths: &BackupPaths,
    sample_from: &[String],
    reference: Option<Reference>,
    prune: bool,
    counts: &mut BTreeMap<String, u64>,
) -> Result<NightlyPass, String> {
    let stamp = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let (staging, s) = (paths.staging.clone(), stamp.clone());
    let dir = tokio::task::spawn_blocking(move || fresh_stamp_dir(&staging, &s))
        .await
        .map_err(|e| format!("staging task: {e}"))??;
    let result = nightly_in(
        rc,
        cfg,
        db,
        paths,
        sample_from,
        reference,
        prune,
        &stamp,
        &dir,
        counts,
    )
    .await;
    let _ = tokio::fs::remove_dir_all(&dir).await;
    result
}

/// Tonight's stamp directory, owner-only, after removing every earlier one. A run killed
/// mid-export leaves a plaintext database and credentials copy that nothing else would sweep.
fn fresh_stamp_dir(staging: &Path, stamp: &str) -> Result<PathBuf, String> {
    let at = |p: &Path, e: std::io::Error| format!("staging {}: {e}", p.display());
    std::fs::create_dir_all(staging).map_err(|e| at(staging, e))?;
    for entry in std::fs::read_dir(staging).map_err(|e| at(staging, e))? {
        let entry = entry.map_err(|e| at(staging, e))?;
        // Stamp directories only; the blob pass's upload list is a file, rewritten each run.
        if entry
            .file_type()
            .map_err(|e| at(&entry.path(), e))?
            .is_dir()
        {
            std::fs::remove_dir_all(entry.path()).map_err(|e| at(&entry.path(), e))?;
        }
    }
    let dir = staging.join(stamp);
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&dir).map_err(|e| at(&dir, e))?;
    Ok(dir)
}

#[allow(clippy::too_many_arguments)]
async fn nightly_in(
    rc: &Rclone,
    cfg: &BackupConfig,
    db: &Database,
    paths: &BackupPaths,
    sample_from: &[String],
    reference: Option<Reference>,
    prune: bool,
    stamp: &str,
    dir: &Path,
    counts: &mut BTreeMap<String, u64>,
) -> Result<NightlyPass, String> {
    // The database, checked by size and not by the export's success alone. A shrink is
    // uploaded all the same: refusing it left the last accepted export the only one, and every
    // night after compared against it and was refused too.
    let raw = dir.join("db.surql");
    db.export(&raw)
        .await
        .map_err(|e| format!("database export: {e}"))?;
    let raw_bytes = tokio::fs::metadata(&raw)
        .await
        .map_err(|e| format!("database export unreadable: {e}"))?
        .len();
    if raw_bytes == 0 {
        return Err("database export is empty".into());
    }
    let wiped = match reference {
        Some(r) => wiped_since(db, r.at).await?,
        None => false,
    };
    let held = held_against(raw_bytes, reference, wiped);
    let gz = dir.join(format!("{stamp}.surql.gz"));
    let (raw2, gz2) = (raw.clone(), gz.clone());
    let gz_bytes = tokio::task::spawn_blocking(move || gzip(&raw2, &gz2))
        .await
        .map_err(|e| format!("gzip task: {e}"))??;
    let _ = tokio::fs::remove_file(&raw).await;
    let gz_arg = gz.to_string_lossy().into_owned();
    let db_dst = format!("db:{stamp}.surql.gz");
    rc.run(&["copyto", gz_arg.as_str(), db_dst.as_str()])
        .await?;
    // Recorded the moment it is up: this is what makes tonight done.
    counts.insert("db_export_bytes".into(), raw_bytes);
    counts.insert("db_export_gz_bytes".into(), gz_bytes);
    if let Some(reference) = held {
        counts.insert(HELD.into(), reference);
    }
    // Round trip: the export must come back through the crypt layer byte for byte.
    let back = dir.join("db-roundtrip.gz");
    let back_arg = back.to_string_lossy().into_owned();
    rc.run(&["copyto", db_dst.as_str(), back_arg.as_str()])
        .await?;
    let (a, b) = (gz.clone(), back.clone());
    let same =
        tokio::task::spawn_blocking(move || Ok::<_, String>(sha256_file(&a)? == sha256_file(&b)?))
            .await
            .map_err(|e| format!("hash task: {e}"))??;
    if !same {
        return Err("database export did not round-trip through the backup unchanged".into());
    }

    // Config: credentials, the app's state files, and the deploy settings.
    let cfg_dir = dir.join("config");
    tokio::fs::create_dir_all(&cfg_dir)
        .await
        .map_err(|e| format!("config staging: {e}"))?;
    let (sources, target) = (paths.config.clone(), cfg_dir.clone());
    let files = tokio::task::spawn_blocking(move || {
        let mut n = 0;
        for src in &sources {
            n += copy_into(src, &target)?;
        }
        Ok::<_, String>(n)
    })
    .await
    .map_err(|e| format!("config copy task: {e}"))??;
    tokio::fs::write(cfg_dir.join("omni-env.txt"), env_dump())
        .await
        .map_err(|e| format!("env dump: {e}"))?;
    let (cfg_src, cfg_dst) = (
        cfg_dir.to_string_lossy().into_owned(),
        format!("config:{stamp}"),
    );
    rc.run(&["copy", cfg_src.as_str(), cfg_dst.as_str()])
        .await?;
    counts.insert("config_files".into(), files + 1);

    // Pruning runs only after tonight's copies are safely up. A held shrink keeps every older
    // export until an export is back over half, or a wipe of his explains the drop.
    if held.is_none() && prune {
        rc.run(&["delete", "db:", "--min-age", KEEP]).await?;
    }
    rc.run(&["delete", "config:", "--min-age", KEEP, "--rmdirs"])
        .await?;

    // Restore check: random blobs must come back hashing to their own names.
    let restore = dir.join("restore");
    tokio::fs::create_dir_all(&restore)
        .await
        .map_err(|e| format!("restore staging: {e}"))?;
    let picks: Vec<String> = sample_from
        .choose_multiple(&mut rand::thread_rng(), RESTORE_SAMPLE)
        .cloned()
        .collect();
    for h in &picks {
        let out = restore.join(h);
        let (from, to) = (format!("blobs:{h}"), out.to_string_lossy().into_owned());
        rc.run(&["copyto", from.as_str(), to.as_str()]).await?;
        let got = tokio::task::spawn_blocking(move || sha256_file(&out))
            .await
            .map_err(|e| format!("hash task: {e}"))??;
        if &got != h {
            return Err(format!("restored blob {h} hashes to {got}"));
        }
    }
    counts.insert("restore_checked".into(), picks.len() as u64);

    // Bucket size, against the free tier. A missing field fails loudly rather than reading as 0.
    let root = cfg.root();
    let size = rc.run(&["size", root.as_str(), "--json"]).await?;
    let bytes = serde_json::from_str::<serde_json::Value>(&size)
        .ok()
        .and_then(|v| v.get("bytes").and_then(|b| b.as_u64()))
        .ok_or_else(|| format!("rclone size --json had no bytes field: {}", size.trim()))?;
    counts.insert("bucket_bytes".into(), bytes);
    Ok(NightlyPass {
        over_size: (bytes > WARN_BYTES).then_some(bytes),
        held_against: held,
    })
}

/// Runs the backup until the process ends. Each tick backs up blobs; the first tick of each UTC
/// day with no successful nightly run also does the nightly pass.
pub struct BackupJob {
    pub cfg: BackupConfig,
    pub db: Database,
    pub paths: BackupPaths,
    pub runs: Arc<dyn RunStore>,
    pub observers: Vec<Arc<dyn RunObserver>>,
}

impl BackupJob {
    pub fn spawn(self) {
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(TICK);
            loop {
                tick.tick().await;
                self.tick().await;
            }
        });
    }

    async fn record(&self, run: RunRecord) {
        if let Err(e) = self.runs.record(&run).await {
            tracing::error!(error = %e, "backup: run not recorded");
        }
        for o in &self.observers {
            o.observe(&run).await;
        }
    }

    async fn tick(&self) {
        let started = Utc::now();
        let rc = match Rclone::new(&self.cfg).await {
            Ok(rc) => rc,
            Err(e) => {
                tracing::error!(error = %e, "backup: rclone unavailable");
                let outcome = RunOutcome::Failure {
                    error: bounded_detail(&e),
                };
                self.record(RunRecord::new(
                    JOB,
                    SUBJECT_BLOBS,
                    started,
                    Utc::now(),
                    outcome,
                ))
                .await;
                return;
            }
        };

        let blobs = back_up_blobs(&rc, &self.db, &self.paths).await;
        let sample = blobs
            .as_ref()
            .map(|b| b.backed_up.clone())
            .unwrap_or_default();
        let (outcome, counts) = match blobs {
            Ok(pass) if !pass.missing.is_empty() => {
                let reason = format!(
                    "{} blob(s) are in the backup but missing on the server and were never purged; \
                     restore them, e.g. {}",
                    pass.missing.len(),
                    pass.missing[0]
                );
                tracing::error!(
                    missing = pass.missing.len(),
                    "backup: blobs lost on the server"
                );
                (RunOutcome::NeedsUser { reason }, pass.counts)
            }
            Ok(pass) => (RunOutcome::Success, pass.counts),
            Err(e) => {
                tracing::error!(error = %e, "backup: blob pass failed");
                (
                    RunOutcome::Failure {
                        error: bounded_detail(&e),
                    },
                    BTreeMap::new(),
                )
            }
        };
        tracing::info!(?counts, "backup: blob pass");
        let mut run = RunRecord::new(JOB, SUBJECT_BLOBS, started, Utc::now(), outcome);
        run.counts = counts;
        self.record(run).await;

        // Unreadable history leaves no reference to hold a shrink against, so that night
        // uploads but prunes nothing: the hold fails closed.
        let (history, prune) = match self
            .runs
            .since(JOB, Utc::now() - chrono::Duration::days(HISTORY_DAYS))
            .await
        {
            Ok(runs) => (runs, true),
            Err(e) => {
                tracing::warn!(error = %e, "backup: nightly history unreadable; running it, no pruning");
                (Vec::new(), false)
            }
        };
        let (done, reference) = nightly_state(&history, Utc::now().date_naive());
        if done {
            return;
        }
        let started = Utc::now();
        let mut counts = BTreeMap::new();
        let pass = nightly(
            &rc,
            &self.cfg,
            &self.db,
            &self.paths,
            &sample,
            reference,
            prune,
            &mut counts,
        )
        .await;
        let outcome = match pass {
            Ok(pass) => {
                let mut asks = Vec::new();
                if let Some(held) = pass.held_against {
                    asks.push(format!(
                        "tonight's database export is {:.0} MB, under half the last accepted \
                         {:.0} MB, and no wipe explains it. It was uploaded; older exports are \
                         kept until an export is back over half",
                        counts["db_export_bytes"] as f64 / 1e6,
                        held as f64 / 1e6
                    ));
                }
                if let Some(bytes) = pass.over_size {
                    asks.push(format!(
                        "the backup bucket holds {:.1} GB, near the free 10 GB",
                        bytes as f64 / 1e9
                    ));
                }
                if asks.is_empty() {
                    RunOutcome::Success
                } else {
                    RunOutcome::NeedsUser {
                        reason: asks.join("; "),
                    }
                }
            }
            Err(e) => {
                tracing::error!(error = %e, "backup: nightly pass failed");
                RunOutcome::Failure {
                    error: bounded_detail(&e),
                }
            }
        };
        tracing::info!(?counts, "backup: nightly pass");
        let mut run = RunRecord::new(JOB, SUBJECT_NIGHTLY, started, Utc::now(), outcome);
        run.counts = counts;
        self.record(run).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secrets(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn full() -> Vec<(&'static str, &'static str)> {
        vec![
            ("backup_endpoint", "https://acct.r2.cloudflarestorage.com"),
            ("backup_access_key_id", "id"),
            ("backup_secret_access_key", "secret"),
            ("backup_bucket", "bucket"),
            ("backup_key", "key"),
        ]
    }

    #[test]
    fn no_backup_secrets_means_off() {
        assert!(
            BackupConfig::from_secrets(&HashMap::new())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn some_backup_secrets_name_the_missing_ones() {
        let err = BackupConfig::from_secrets(&secrets(&full()[..2]))
            .err()
            .unwrap();
        assert!(
            err.contains("backup_bucket") && err.contains("backup_key"),
            "{err}"
        );
    }

    #[test]
    fn a_plain_http_endpoint_is_refused() {
        let mut s = full();
        s[0] = ("backup_endpoint", "http://acct.r2.cloudflarestorage.com");
        assert!(BackupConfig::from_secrets(&secrets(&s)).is_err());
    }

    #[test]
    fn the_prefix_must_be_a_folder() {
        let mut s = full();
        s.push(("backup_prefix", "dev"));
        assert!(BackupConfig::from_secrets(&secrets(&s)).is_err());
        s.pop();
        s.push(("backup_prefix", "dev/"));
        let cfg = BackupConfig::from_secrets(&secrets(&s)).unwrap().unwrap();
        assert_eq!(cfg.root(), "r2:bucket/dev/");
    }

    #[test]
    fn only_full_hashes_count_as_blobs() {
        let h = "0039f76ba72ff2adea6617571e42b11b418340b80cce378883699c94ddb079de";
        assert!(is_blob_name(h));
        assert!(!is_blob_name(".tmp-01M821MAF3GYZW1DZM6HJHWMRJ"));
        assert!(!is_blob_name(&h.to_uppercase()));
        assert!(!is_blob_name(&h[1..]));
    }

    #[test]
    fn gzip_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("a"), dir.path().join("a.gz"));
        std::fs::write(&src, "x".repeat(10_000)).unwrap();
        let n = gzip(&src, &dst).unwrap();
        assert!(n > 0 && n < 10_000);
        let mut out = String::new();
        use std::io::Read;
        flate2::read::GzDecoder::new(std::fs::File::open(&dst).unwrap())
            .read_to_string(&mut out)
            .unwrap();
        assert_eq!(out.len(), 10_000);
    }

    #[test]
    fn config_copy_keeps_the_tree_and_skips_what_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("state");
        std::fs::create_dir_all(src.join("omni-me")).unwrap();
        std::fs::write(src.join("omni-me/paused_sources.toml"), "x").unwrap();
        let dst = dir.path().join("out");
        std::fs::create_dir_all(&dst).unwrap();
        assert_eq!(copy_into(&src, &dst).unwrap(), 1);
        assert!(dst.join("state/omni-me/paused_sources.toml").exists());
        assert_eq!(copy_into(&dir.path().join("absent"), &dst).unwrap(), 0);
    }

    #[test]
    fn a_new_stamp_sweeps_a_killed_run_and_keeps_the_upload_list() {
        let dir = tempfile::tempdir().unwrap();
        let staging = dir.path().join("backup-staging");
        std::fs::create_dir_all(staging.join("20261201T000000Z/config")).unwrap();
        std::fs::write(staging.join("20261201T000000Z/db.surql"), "plaintext").unwrap();
        std::fs::write(staging.join("blobs-to-upload.txt"), "h\n").unwrap();

        let new = fresh_stamp_dir(&staging, "20261212T000000Z").unwrap();
        assert!(!staging.join("20261201T000000Z").exists());
        assert!(staging.join("blobs-to-upload.txt").exists());
        assert!(new.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&new).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }

    fn nightly_run(
        ended: &str,
        outcome: RunOutcome,
        counts: &[(&str, u64)],
    ) -> crate::jobs::runs::RunRecord {
        let at = chrono::DateTime::parse_from_rfc3339(ended)
            .unwrap()
            .with_timezone(&Utc);
        let mut run = crate::jobs::runs::RunRecord::new(JOB, SUBJECT_NIGHTLY, at, at, outcome);
        run.counts = counts.iter().map(|(k, v)| (k.to_string(), *v)).collect();
        run
    }

    #[test]
    fn a_night_is_done_once_an_export_is_up_whatever_the_outcome() {
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 13).unwrap();
        let asked = nightly_run(
            "2026-12-13T03:00:00Z",
            RunOutcome::NeedsUser {
                reason: "bucket".into(),
            },
            &[("db_export_bytes", 100)],
        );
        assert!(
            nightly_state(&[asked], today).0,
            "a NeedsUser upload repeated hourly"
        );

        let failed_before_upload = nightly_run(
            "2026-12-13T03:00:00Z",
            RunOutcome::Failure {
                error: "export".into(),
            },
            &[],
        );
        assert!(
            !nightly_state(&[failed_before_upload], today).0,
            "nothing reached the backup, so tonight is not done"
        );
    }

    #[test]
    fn a_held_export_is_never_the_reference() {
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 13).unwrap();
        // Newest first, as `RunStore::since` returns them.
        let runs = [
            nightly_run(
                "2026-12-12T03:00:00Z",
                RunOutcome::NeedsUser {
                    reason: "held".into(),
                },
                &[("db_export_bytes", 40), (HELD, 100)],
            ),
            nightly_run(
                "2026-12-11T03:00:00Z",
                RunOutcome::Success,
                &[("db_export_bytes", 100)],
            ),
        ];
        let (done, reference) = nightly_state(&runs, today);
        assert!(!done);
        assert_eq!(reference.map(|r| r.bytes), Some(100));

        // The accepted run has aged out of the window: the hold carries itself forward.
        let (_, reference) = nightly_state(&runs[..1], today);
        assert_eq!(
            reference.map(|r| r.bytes),
            Some(100),
            "an expired reference let a held shrink through"
        );
    }

    #[test]
    fn a_shrink_is_held_unless_his_wipe_explains_it() {
        let reference = Some(Reference {
            bytes: 100,
            at: Utc::now(),
        });
        assert_eq!(held_against(40, reference, false), Some(100));
        assert_eq!(
            held_against(40, reference, true),
            None,
            "his wipe explains it"
        );
        assert_eq!(
            held_against(60, reference, false),
            None,
            "over half is normal"
        );
        assert_eq!(
            held_against(1, None, false),
            None,
            "nothing to compare with"
        );
    }

    /// A bucket that lists what it was given and records every command.
    struct FakeRemote {
        listing: Vec<String>,
        calls: std::sync::Mutex<Vec<Vec<String>>>,
    }

    #[async_trait::async_trait]
    impl Remote for FakeRemote {
        async fn run(&self, args: &[&str]) -> Result<String, String> {
            self.calls
                .lock()
                .unwrap()
                .push(args.iter().map(|a| a.to_string()).collect());
            Ok(match args.first() {
                Some(&"lsf") => self.listing.join("\n"),
                _ => String::new(),
            })
        }
    }

    /// The purge filter decides which off-box copies are deleted, and the bucket holds the only
    /// other copy of a blob (review T1). One purged document, one live, and one purged whose
    /// blob a live one shares: only the first blob may leave the backup.
    #[tokio::test]
    async fn only_a_blob_every_holder_purged_leaves_the_backup() {
        use crate::events::{
            DocumentsProjection, EventStore, NewEvent, ProjectionRunner, SurrealEventStore,
        };
        let (gone, live, shared) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
        let db = crate::db::test_db().await;
        let runner = ProjectionRunner::new(db.clone(), vec![Box::new(DocumentsProjection)]);
        runner.init_all().await.unwrap();
        let store = SurrealEventStore::new(db.clone());
        let archived = |doc: &str, sha: &str| {
            (
                "document_archived",
                doc.to_string(),
                serde_json::json!({"document_id": doc, "sha256": sha, "filename": "f.pdf",
                    "mime_type": "application/pdf", "size": 1,
                    "archived_at": "2026-12-01T00:00:00Z", "source": "upload",
                    "text_source": "none"}),
            )
        };
        let purge = |doc: &str| {
            (
                "document_purged",
                doc.to_string(),
                serde_json::json!({"document_id": doc, "purged_at": "2026-12-02T00:00:00Z"}),
            )
        };
        for (kind, doc, payload) in [
            archived("d1", &gone),
            archived("d2", &live),
            archived("d3", &shared),
            archived("d4", &shared),
            purge("d1"),
            purge("d3"),
        ] {
            let stored = store
                .append(NewEvent {
                    id: None,
                    event_type: kind.into(),
                    aggregate_id: doc,
                    timestamp: Utc::now(),
                    device_id: "d".into(),
                    payload,
                })
                .await
                .unwrap();
            runner.apply_events(&[stored]).await.unwrap();
        }
        let all = [gone.clone(), live.clone(), shared.clone()];
        assert_eq!(
            purged(&db, &all).await.unwrap(),
            BTreeSet::from([gone.clone()])
        );

        // None of the three is on the box; the bucket holds all three.
        let dir = tempfile::tempdir().unwrap();
        let paths = BackupPaths {
            blob_dir: dir.path().join("blobs"),
            staging: dir.path().join("staging"),
            config: vec![],
        };
        std::fs::create_dir_all(&paths.blob_dir).unwrap();
        let remote = FakeRemote {
            listing: all.to_vec(),
            calls: Default::default(),
        };
        let pass = back_up_blobs(&remote, &db, &paths).await.unwrap();
        let deletes: Vec<Vec<String>> = remote
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c[0] == "deletefile")
            .cloned()
            .collect();
        assert_eq!(
            deletes,
            [vec!["deletefile".to_string(), format!("blobs:{gone}")]]
        );
        assert_eq!(pass.counts["deleted_purged"], 1);
        assert_eq!(pass.counts["missing_here"], 2);
    }

    /// The nightly export is the artifact a restore imports, so import it (review T2): every
    /// table comes back with its rows, and the log in its stored order.
    #[tokio::test]
    async fn the_nightly_export_imports_whole() {
        use crate::events::{
            BudgetProjection, EventStore, NewEvent, NotesProjection, ProjectionRunner,
            SurrealEventStore, TasksProjection,
        };
        let db = crate::db::test_db().await;
        let runner = ProjectionRunner::new(
            db.clone(),
            vec![
                Box::new(NotesProjection),
                Box::new(BudgetProjection),
                Box::new(TasksProjection),
            ],
        );
        runner.init_all().await.unwrap();
        let store = SurrealEventStore::new(db.clone());
        let events = [
            (
                "journal_entry_created",
                "2026-12-01",
                serde_json::json!({"journal_id": "2026-12-01", "date": "2026-12-01",
                                   "raw_text": "a line"}),
            ),
            (
                "transaction_recorded",
                "T1",
                serde_json::json!({"txn_id": "T1", "date": "2026-12-01", "description": "Bread",
                    "postings": [
                        {"account": "Assets:Cash", "commodity": "CAD", "amount": "-4"},
                        {"account": "Expenses:Food", "commodity": "CAD", "amount": "4"}]}),
            ),
            (
                "task_created",
                "K1",
                serde_json::json!({"task_id": "K1", "title": "Call the bank"}),
            ),
        ];
        for (kind, aggregate, payload) in events {
            let stored = store
                .append(NewEvent {
                    id: None,
                    event_type: kind.into(),
                    aggregate_id: aggregate.into(),
                    timestamp: Utc::now(),
                    device_id: "d".into(),
                    payload,
                })
                .await
                .unwrap();
            runner.apply_events(&[stored]).await.unwrap();
        }

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("db.surql");
        db.export(&file).await.unwrap();
        // A restore lands in an empty database: no schema of its own before the import.
        let restored = db.clone();
        restored
            .use_ns(format!("restore_{}", ulid::Ulid::new()))
            .use_db("restored")
            .await
            .unwrap();
        restored.import(&file).await.unwrap();

        for table in [
            "events",
            "journal_entries",
            "transactions",
            "tasks",
            "edit_stamps",
            "projection_versions",
        ] {
            let count = |d: Database| async move {
                let mut r = d
                    .query(format!("SELECT count() AS n FROM {table} GROUP ALL"))
                    .await
                    .unwrap();
                r.take::<Vec<serde_json::Value>>(0).unwrap()
            };
            assert_eq!(
                count(restored.clone()).await,
                count(db.clone()).await,
                "{table} came back different"
            );
        }
        let order = |d: Database| async move {
            let mut r = d
                .query("SELECT VALUE meta::id(id) FROM events ORDER BY received_at, id")
                .await
                .unwrap();
            r.take::<Vec<String>>(0).unwrap()
        };
        assert_eq!(order(restored).await, order(db).await);
    }
}
