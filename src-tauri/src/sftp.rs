use base64::{engine::general_purpose::STANDARD as B64, Engine};
use russh_sftp::client::SftpSession;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};

/// 编辑会话：远端文件下载到本地临时目录，外部编辑器改动后轮询 + sha256 自动回传。
const MAX_EDIT_BYTES: u64 = 4 * 1024 * 1024;
/// 文本预览最多读 1 MiB；超出部分截断，前端提示「仅显示前 1 MiB」。
const PREVIEW_TEXT_BYTES: u64 = 1024 * 1024;
/// 图片预览上限 8 MiB：base64 后经 IPC 体积约 10.7 MB，再大不划算。
const PREVIEW_IMAGE_BYTES: u64 = 8 * 1024 * 1024;
/// 头部嗅探长度：用于图片魔数、NUL 二进制判定与 BOM 识别。
const PREVIEW_SNIFF_BYTES: usize = 8192;
/// 内置编辑保存上限：预览本身只开放 1 MiB，留足增长余量但挡住误操作。
const MAX_SAVE_BYTES: usize = 4 * 1024 * 1024;
/// 递归搜索上限：防止在 / 或大仓库上把 SFTP 拖死
const SEARCH_MAX_HITS: usize = 500;
const SEARCH_MAX_MATCHES_PER_FILE: usize = 50;
const SEARCH_MAX_ENTRIES: u64 = 20000;
const SEARCH_MAX_FILES: u64 = 1000;
const SEARCH_MAX_DEPTH: usize = 32;
const SEARCH_MAX_FILE_BYTES: u64 = 1024 * 1024;
const EDIT_STATUS_EVENT: &str = "sftp-edit-status";
const DISCONNECTED_MSG: &str = "SFTP 连接已断开";

#[derive(Clone, Serialize)]
pub struct PreviewPayload {
    /// text | image | binary | too_large
    pub kind: String,
    /// 文本/图片字节的 base64；binary/too_large 为空
    pub data: String,
    pub mime: Option<String>,
    pub size: Option<u64>,
    pub mtime: u64,
    pub mode: Option<u32>,
    pub truncated: bool,
    /// 检测到 UTF-16 BOM 时给出 utf-16le / utf-16be，前端据此解码
    pub encoding_hint: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct SaveOutcome {
    /// 远端在读取后又被改动（mtime/size 不符），未写入
    pub conflict: bool,
    pub size: u64,
    pub mtime: u64,
}

#[derive(Clone, Serialize)]
pub struct PathInfo {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
}

#[derive(Clone, Serialize)]
pub struct GitRepoInfo {
    pub is_repo: bool,
    /// `git rev-parse --show-toplevel` 的结果；不是仓库时为空
    pub root: String,
    /// 当前分支名；分离头指针时为短 hash
    pub branch: String,
}

#[derive(Clone, Serialize)]
pub struct GitCommit {
    pub hash: String,
    pub short: String,
    /// 父提交 hash（首个是第一父提交），用于前端画分叉图
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    /// unix 秒
    pub time: u64,
    pub subject: String,
    /// `%D` 的引用装饰，如 "HEAD -> master"、"tag: v1.0"、"origin/master"
    pub refs: Vec<String>,
    /// 提交完整信息（含正文）
    pub message: String,
}

#[derive(Clone, Serialize)]
pub struct GitFileChange {
    /// A/M/D/R/C/T 等 `--name-status` 状态
    pub status: String,
    pub path: String,
    pub old_path: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct GitDiff {
    pub text: String,
    pub truncated: bool,
}

#[derive(Clone, Serialize)]
pub struct GitCommitFiles {
    pub files: Vec<GitFileChange>,
    /// 改动文件超过上限，列表只保留了前一部分
    pub truncated: bool,
}

#[derive(Clone, Serialize)]
pub struct GitRef {
    /// 短名，如 master、origin/master、v1.0.0
    pub name: String,
    /// branch | remote | tag
    pub kind: String,
    /// 指向的提交（annotated tag 已剥离到 commit）
    pub hash: String,
}

#[derive(Clone, Serialize)]
pub struct SearchHit {
    pub path: String,
    pub name: String,
    pub size: u64,
    /// 文本内容搜索时为首次命中的行号（1 起）
    pub line: Option<u32>,
    /// 首次命中的整行（截断到 200 字符）
    pub snippet: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct SearchOutcome {
    pub hits: Vec<SearchHit>,
    /// 达到条数/条目/文件/深度上限，或跳过了超大文件
    pub truncated: bool,
    pub cancelled: bool,
    pub scanned: u64,
    /// 无权限等被跳过的目录/文件数
    pub skipped: u64,
}

#[derive(Clone, Serialize)]
pub struct EditInfo {
    pub edit_id: String,
    pub remote: String,
    pub local_path: String,
    pub status: String,
    pub size: u64,
    pub mtime: u64,
    pub message: String,
}

#[derive(Clone, Serialize)]
pub struct EditUploadOutcome {
    pub conflict: bool,
    pub size: u64,
    pub mtime: u64,
    pub mode: Option<u32>,
}

pub struct EditSession {
    pub sid: String,
    pub remote: String,
    pub local: String,
    pub dir: String,
    pub remote_mtime: u64,
    pub remote_size: u64,
    /// 最近一次成功同步内容的 sha256，用来判断本地是否真的变了
    pub last_hash: String,
    pub status: String,
    pub message: String,
    /// 停掉 watcher 用的取消信号
    pub cancel: Option<oneshot::Sender<()>>,
}

impl EditSession {
    fn info(&self, edit_id: &str) -> EditInfo {
        EditInfo {
            edit_id: edit_id.to_string(),
            remote: self.remote.clone(),
            local_path: self.local.clone(),
            status: self.status.clone(),
            size: self.remote_size,
            mtime: self.remote_mtime,
            message: self.message.clone(),
        }
    }
}

#[derive(Default)]
pub struct EditRegistry {
    pub sessions: HashMap<String, EditSession>,
}

// ---------- 权限位 / 所有者 ----------

#[cfg(unix)]
mod unix_perm {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::sync::OnceLock;

    fn passwd_map() -> &'static std::collections::HashMap<u32, String> {
        static PASSWD: OnceLock<std::collections::HashMap<u32, String>> = OnceLock::new();
        PASSWD.get_or_init(|| {
            let mut m = std::collections::HashMap::new();
            if let Ok(raw) = std::fs::read_to_string("/etc/passwd") {
                for line in raw.lines() {
                    let mut it = line.split(':');
                    if let (Some(name), Some(uid)) = (it.next(), it.next().and_then(|s| s.parse::<u32>().ok())) {
                        m.insert(uid, name.to_string());
                    }
                }
            }
            m
        })
    }

    fn group_map() -> &'static std::collections::HashMap<u32, String> {
        static GROUP: OnceLock<std::collections::HashMap<u32, String>> = OnceLock::new();
        GROUP.get_or_init(|| {
            let mut m = std::collections::HashMap::new();
            if let Ok(raw) = std::fs::read_to_string("/etc/group") {
                for line in raw.lines() {
                    let mut it = line.split(':');
                    if let (Some(name), Some(gid)) = (it.next(), it.next().and_then(|s| s.parse::<u32>().ok())) {
                        m.insert(gid, name.to_string());
                    }
                }
            }
            m
        })
    }

    pub fn mode_of(md: &std::fs::Metadata) -> Option<u32> {
        Some(md.permissions().mode() & 0o7777)
    }

    /// 仅用于本机文件；远端属主名由服务端 attrs 的 user/group 字段给出
    pub fn owner_of(md: &std::fs::Metadata) -> Option<String> {
        let uid = md.uid();
        Some(passwd_map().get(&uid).cloned().unwrap_or_else(|| uid.to_string()))
    }

    pub fn group_of(md: &std::fs::Metadata) -> Option<String> {
        let gid = md.gid();
        Some(group_map().get(&gid).cloned().unwrap_or_else(|| gid.to_string()))
    }

    pub fn apply(path: &str, mode: u32) {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode & 0o7777));
    }
}

#[cfg(not(unix))]
mod unix_perm {
    pub fn mode_of(_md: &std::fs::Metadata) -> Option<u32> { None }
    pub fn owner_of(_md: &std::fs::Metadata) -> Option<String> { None }
    pub fn group_of(_md: &std::fs::Metadata) -> Option<String> { None }
    pub fn apply(_path: &str, _mode: u32) {}
}

// ---------- 会话侧 worker ----------

pub enum SftpJob {
    List {
        path: String,
        reply: oneshot::Sender<Result<Vec<SftpEntry>, String>>,
    },
    Mkdir {
        path: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Remove {
        path: String,
        recursive: bool,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Rename {
        from: String,
        to: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Upload {
        local: String,
        remote: String,
        transfer_id: String,
    },
    Download {
        remote: String,
        local: String,
        transfer_id: String,
    },
    Cancel {
        transfer_id: String,
    },
    Canonicalize {
        path: String,
        reply: oneshot::Sender<Result<String, String>>,
    },
    EditDownload {
        remote: String,
        local: String,
        reply: oneshot::Sender<Result<(u64, u64, Option<u32>), String>>,
    },
    EditUpload {
        remote: String,
        local: String,
        force: bool,
        expect_mtime: u64,
        expect_size: u64,
        reply: oneshot::Sender<Result<EditUploadOutcome, String>>,
    },
    Preview {
        path: String,
        reply: oneshot::Sender<Result<PreviewPayload, String>>,
    },
    SaveText {
        path: String,
        data: Vec<u8>,
        expect_mtime: u64,
        expect_size: u64,
        force: bool,
        reply: oneshot::Sender<Result<SaveOutcome, String>>,
    },
    Stat {
        path: String,
        reply: oneshot::Sender<Result<PathInfo, String>>,
    },
    SearchFiles {
        root: String,
        query: String,
        case_sensitive: bool,
        whole_match: bool,
        recursive: bool,
        cancel: Arc<AtomicBool>,
        reply: oneshot::Sender<Result<SearchOutcome, String>>,
    },
    SearchText {
        root: String,
        query: String,
        filter: String,
        include_binary: bool,
        case_sensitive: bool,
        whole_match: bool,
        encoding: String,
        recursive: bool,
        cancel: Arc<AtomicBool>,
        reply: oneshot::Sender<Result<SearchOutcome, String>>,
    },
    GitInfo {
        dir: String,
        reply: oneshot::Sender<Result<GitRepoInfo, String>>,
    },
    GitLog {
        root: String,
        path: Option<String>,
        follow: bool,
        limit: u32,
        skip: u32,
        reply: oneshot::Sender<Result<Vec<GitCommit>, String>>,
    },
    GitFiles {
        root: String,
        rev: String,
        reply: oneshot::Sender<Result<GitCommitFiles, String>>,
    },
    GitRefs {
        root: String,
        reply: oneshot::Sender<Result<Vec<GitRef>, String>>,
    },
    CopyPath {
        from: String,
        to: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    GitDiff {
        root: String,
        from: String,
        to: Option<String>,
        path: Option<String>,
        reply: oneshot::Sender<Result<GitDiff, String>>,
    },
    GitCommitDiff {
        root: String,
        rev: String,
        path: String,
        reply: oneshot::Sender<Result<GitDiff, String>>,
    },
}

#[derive(Default)]
pub struct SftpRegistry {
    pub entries: HashMap<String, mpsc::UnboundedSender<SftpJob>>,
    /// 进行中的搜索：search_id -> 取消标记
    pub searches: HashMap<String, Arc<AtomicBool>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SftpEntry {
    pub name: String,
    pub path: String,
    pub size: u64,
    pub is_dir: bool,
    /// 自身是软链接（is_dir 反映的是链接指向的目标）
    pub is_link: bool,
    pub modified: u64,
    pub mode: Option<u32>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    /// 服务端若下发了属主名则优先用它，否则前端回退显示 uid
    pub user: Option<String>,
    pub group: Option<String>,
}

#[derive(Clone, Serialize)]
struct ProgressPayload {
    id: String,
    done: u64,
    total: u64,
}

#[derive(Clone, Serialize)]
struct DonePayload {
    id: String,
    ok: bool,
    error: String,
}

const CHUNK: usize = 64 * 1024;

/// 由会话侧调用：channel 已打开并完成 subsystem 请求。keepalive 保持底层 SSH 连接存活。
pub fn spawn_worker(
    app: AppHandle,
    sid: String,
    session: SftpSession,
    keepalive: russh::client::Handle<crate::session::LtermHandler>,
    guards: Vec<crate::jump::JumpGuard>,
) -> mpsc::UnboundedSender<SftpJob> {
    let sftp = Arc::new(session);
    let handle = Arc::new(keepalive);
    let (tx, mut rx) = mpsc::unbounded_channel::<SftpJob>();
    let registry_sid = sid.clone();
    tauri::async_runtime::spawn(async move {
        let _guards = guards;
        let mut transfers: HashMap<String, oneshot::Sender<()>> = HashMap::new();
        while let Some(job) = rx.recv().await {
            match job {
                SftpJob::List { path, reply } => {
                    let sftp = sftp.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = reply.send(remote_list(&sftp, &path).await);
                    });
                }
                SftpJob::Mkdir { path, reply } => {
                    let sftp = sftp.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = reply.send(sftp.create_dir(&path).await.map_err(|e| e.to_string()));
                    });
                }
                SftpJob::Rename { from, to, reply } => {
                    let sftp = sftp.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = reply.send(sftp.rename(&from, &to).await.map_err(|e| e.to_string()));
                    });
                }
                SftpJob::Remove { path, recursive, reply } => {
                    let sftp = sftp.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = reply.send(remote_remove(&sftp, &path, recursive).await);
                    });
                }
                SftpJob::Upload { local, remote, transfer_id } => {
                    let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
                    transfers.insert(transfer_id.clone(), cancel_tx);
                    let sftp = sftp.clone();
                    let app = app.clone();
                    tauri::async_runtime::spawn(async move {
                        let (okv, msg) = match upload_one(&app, &sftp, &local, &remote, &transfer_id, cancel_rx).await {
                            Ok(()) => (true, String::new()),
                            Err(e) => (false, e),
                        };
                        let _ = app.emit("sftp-done", DonePayload { id: transfer_id, ok: okv, error: msg });
                    });
                }
                SftpJob::Download { remote, local, transfer_id } => {
                    let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
                    transfers.insert(transfer_id.clone(), cancel_tx);
                    let sftp = sftp.clone();
                    let app = app.clone();
                    tauri::async_runtime::spawn(async move {
                        let (okv, msg) = match download_one(&app, &sftp, &remote, &local, &transfer_id, cancel_rx).await {
                            Ok(()) => (true, String::new()),
                            Err(e) => (false, e),
                        };
                        let _ = app.emit("sftp-done", DonePayload { id: transfer_id, ok: okv, error: msg });
                    });
                }
                SftpJob::Canonicalize { path, reply } => {
                    let sftp = sftp.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = reply.send(sftp.canonicalize(&path).await.map_err(|e| e.to_string()));
                    });
                }
                SftpJob::EditDownload { remote, local, reply } => {
                    let sftp = sftp.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = reply.send(edit_download(&sftp, &remote, &local).await);
                    });
                }
                SftpJob::EditUpload { remote, local, force, expect_mtime, expect_size, reply } => {
                    let sftp = sftp.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = reply.send(edit_upload(&sftp, &remote, &local, force, expect_mtime, expect_size).await);
                    });
                }
                SftpJob::Preview { path, reply } => {
                    let sftp = sftp.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = reply.send(preview_core(&sftp, &path).await);
                    });
                }
                SftpJob::SaveText { path, data, expect_mtime, expect_size, force, reply } => {
                    let sftp = sftp.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = reply.send(save_text_core(&sftp, &path, data, expect_mtime, expect_size, force).await);
                    });
                }
                SftpJob::Stat { path, reply } => {
                    let sftp = sftp.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = reply.send(stat_core(&sftp, &path).await);
                    });
                }
                SftpJob::SearchFiles { root, query, case_sensitive, whole_match, recursive, cancel, reply } => {
                    let sftp = sftp.clone();
                    let handle = handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = reply.send(
                            search_files_exec(
                                &sftp, &handle, &root, &query, case_sensitive, whole_match, recursive, &cancel,
                            ).await,
                        );
                    });
                }
                SftpJob::SearchText {
                    root, query, filter, include_binary, case_sensitive, whole_match, encoding, recursive, cancel, reply,
                } => {
                    let sftp = sftp.clone();
                    let handle = handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = reply.send(
                            search_text_exec(
                                &sftp, &handle, &root, &query, &filter, include_binary,
                                case_sensitive, whole_match, &encoding, recursive, &cancel,
                            ).await,
                        );
                    });
                }
                SftpJob::Cancel { transfer_id } => {
                    if let Some(tx) = transfers.remove(&transfer_id) {
                        let _ = tx.send(());
                    }
                }
                SftpJob::GitInfo { dir, reply } => {
                    let handle = handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = reply.send(git_info_exec(&handle, &dir).await);
                    });
                }
                SftpJob::GitLog { root, path, follow, limit, skip, reply } => {
                    let handle = handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = reply.send(git_log_exec(&handle, &root, path.as_deref(), follow, limit, skip).await);
                    });
                }
                SftpJob::GitFiles { root, rev, reply } => {
                    let handle = handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = reply.send(git_files_exec(&handle, &root, &rev).await);
                    });
                }
                SftpJob::GitRefs { root, reply } => {
                    let handle = handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = reply.send(git_refs_exec(&handle, &root).await);
                    });
                }
                SftpJob::CopyPath { from, to, reply } => {
                    let handle = handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = reply.send(copy_path_exec(&handle, &from, &to).await);
                    });
                }
                SftpJob::GitDiff { root, from, to, path, reply } => {
                    let handle = handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = reply.send(git_diff_exec(&handle, &root, &from, to.as_deref(), path.as_deref()).await);
                    });
                }
                SftpJob::GitCommitDiff { root, rev, path, reply } => {
                    let handle = handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = reply.send(git_commit_diff_exec(&handle, &root, &rev, &path).await);
                    });
                }
            }
        }
        let _ = sftp.close().await;
        // 连接断开后编辑会话已经没有意义：停掉 watcher 并清理临时目录
        {
            let state = app.state::<Mutex<EditRegistry>>();
            let mut guard = state.lock().unwrap();
            let ids: Vec<String> = guard
                .sessions
                .iter()
                .filter(|(_, s)| s.sid == registry_sid)
                .map(|(id, _)| id.clone())
                .collect();
            for id in ids {
                if let Some(mut s) = guard.sessions.remove(&id) {
                    if let Some(c) = s.cancel.take() {
                        let _ = c.send(());
                    }
                    let _ = std::fs::remove_dir_all(&s.dir);
                }
            }
        }
        if let Ok(mut guard) = app.state::<Mutex<SftpRegistry>>().lock() {
            guard.entries.remove(&registry_sid);
        }
    });
    tx
}

pub async fn remote_list(sftp: &SftpSession, path: &str) -> Result<Vec<SftpEntry>, String> {
    let canon = sftp.canonicalize(path).await.map_err(|e| format!("路径解析失败: {e}"))?;
    let mut out = Vec::new();
    let mut entries = sftp.read_dir(&canon).await.map_err(|e| format!("列目录失败: {e}"))?;
    while let Some(e) = entries.next() {
        let meta = e.metadata();
        let name = e.file_name();
        let child = join_posix(&canon, &name);
        let mut is_dir = meta.is_dir();
        let mut is_link = false;
        let mut size = meta.size.unwrap_or(0);
        // readdir 返回的是 lstat 结果：软链接一律标成非目录，既显示成文件也双击不进去。
        // 指向目录的链接要再 stat 一次目标；断链就按普通文件处理。
        if meta.is_symlink() {
            is_link = true;
            match sftp.metadata(&child).await {
                Ok(t) => {
                    is_dir = t.is_dir();
                    size = t.len();
                }
                // 有的服务端 stat(链接路径) 不跟随或受目录权限限制，再退一步用 realpath 解析后重试；
                // 仍失败就按普通文件处理（前端双击时会再按目录试一次）
                Err(_) => {
                    if let Ok(real) = sftp.canonicalize(&child).await {
                        if let Ok(t2) = sftp.metadata(&real).await {
                            is_dir = t2.is_dir();
                            size = t2.len();
                        }
                    }
                }
            }
        }
        out.push(SftpEntry {
            name,
            path: child,
            size,
            is_dir,
            is_link,
            modified: meta.mtime.unwrap_or(0) as u64,
            mode: meta.permissions.map(|p| p & 0o7777),
            uid: meta.uid,
            gid: meta.gid,
            user: meta.user,
            group: meta.group,
        });
    }
    out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(out)
}

pub async fn remote_remove(sftp: &SftpSession, path: &str, recursive: bool) -> Result<(), String> {
    if !recursive {
        if sftp.remove_file(path).await.is_err() {
            sftp.remove_dir(path).await.map_err(|e| format!("删除失败: {e}"))?;
        }
        return Ok(());
    }
    const DMARK: &str = "\u{0}dir\u{0}";
    let mut stack = vec![path.to_string()];
    while let Some(p) = stack.pop() {
        if let Some(dir) = p.strip_prefix(DMARK) {
            sftp.remove_dir(dir).await.map_err(|e| format!("删除目录失败: {e}"))?;
            continue;
        }
        if sftp.remove_file(&p).await.is_ok() {
            continue;
        }
        let mut rd = sftp.read_dir(&p).await.map_err(|e| format!("遍历失败: {e}"))?;
        stack.push(format!("{DMARK}{p}")); // 先压标记，子项在 LIFO 中先处理
        while let Some(e) = rd.next() {
            stack.push(e.path());
        }
    }
    Ok(())
}

fn join_posix(base: &str, name: &str) -> String {
    if base.ends_with('/') {
        format!("{base}{name}")
    } else {
        format!("{base}/{name}")
    }
}

async fn remote_mkdir_p(sftp: &SftpSession, path: &str) -> Result<(), String> {
    let absolute = path.starts_with('/');
    let mut acc = String::new();
    let mut parts = Vec::new();
    for seg in path.split('/').filter(|s| !s.is_empty() && *s != ".") {
        acc = if acc.is_empty() {
            if absolute { format!("/{seg}") } else { seg.to_string() }
        } else {
            format!("{acc}/{seg}")
        };
        parts.push(acc.clone());
    }
    for p in parts {
        if p == "/" {
            continue;
        }
        if sftp.create_dir(&p).await.is_err() && sftp.metadata(&p).await.is_err() {
            return Err(format!("创建远端目录失败: {p}"));
        }
    }
    Ok(())
}

fn collect_local_tree(root: &Path, prefix: &str, out: &mut Vec<(PathBuf, String, u64)>) -> Result<(), String> {
    let rd = std::fs::read_dir(root).map_err(|e| format!("读取本地目录失败: {e}"))?;
    for e in rd.flatten() {
        let ft = match e.file_type() {
            Ok(ft) => ft,
            Err(_) => continue,
        };
        let name = e.file_name().to_string_lossy().into_owned();
        let rel = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
        if ft.is_dir() {
            collect_local_tree(&e.path(), &rel, out)?;
        } else if ft.is_file() {
            let size = e.metadata().map(|m| m.len()).unwrap_or(0);
            out.push((e.path(), rel, size));
        }
    }
    Ok(())
}

fn collect_remote(prefix: &str, name: &str) -> String {
    if prefix.is_empty() { name.to_string() } else { format!("{prefix}/{name}") }
}

fn collect_remote_tree<'a>(
    sftp: &'a SftpSession,
    root: String,
    prefix: String,
    out: &'a mut Vec<(String, String, u64)>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>> {
    Box::pin(async move {
        let mut rd = sftp.read_dir(&root).await.map_err(|e| format!("遍历远端目录失败: {e}"))?;
        while let Some(e) = rd.next() {
            let name = e.file_name();
            if name == "." || name == ".." {
                continue;
            }
            let rel = collect_remote(&prefix, &name);
            let full = join_posix(&root, &name);
            let md = e.metadata();
            if md.is_dir() {
                collect_remote_tree(sftp, full, rel, out).await?;
            } else {
                let size = md.size.unwrap_or(0);
                out.push((full, rel, size));
            }
        }
        Ok(())
    })
}

pub async fn upload_core(
    sftp: &SftpSession,
    local: &str,
    remote: &str,
    mut cancel: Option<&mut oneshot::Receiver<()>>,
    progress: &mut (dyn FnMut(u64, u64) + Send),
) -> Result<(), String> {
    let mut lf = tokio::fs::File::open(local).await.map_err(|e| format!("打开本地文件失败: {e}"))?;
    let total = lf.metadata().await.map(|m| m.len()).unwrap_or(0);
    let mut rf = sftp.create(remote).await.map_err(|e| format!("创建远端文件失败: {e}"))?;
    let mut buf = vec![0u8; CHUNK];
    let mut done: u64 = 0;
    let mut last_emit = std::time::Instant::now();
    loop {
        if let Some(c) = cancel.as_mut() {
            if tokio::time::timeout(std::time::Duration::ZERO, &mut *c).await.is_ok() {
                return Err("已取消".to_string());
            }
        }
        let n = lf.read(&mut buf).await.map_err(|e| format!("本地读取失败: {e}"))?;
        if n == 0 {
            break;
        }
        rf.write_all(&buf[..n]).await.map_err(|e| format!("远端写入失败: {e}"))?;
        done += n as u64;
        if last_emit.elapsed().as_millis() >= 100 {
            last_emit = std::time::Instant::now();
            progress(done, total);
        }
    }
    rf.flush().await.map_err(|e| e.to_string())?;
    rf.close().await.map_err(|e| e.to_string())?;
    // 把本地权限位带到远端（sftp create 默认按 umask 建为 0644，会丢掉 x 位）
    if let Ok(md) = tokio::fs::metadata(local).await {
        if let Some(mode) = unix_perm::mode_of(&md) {
            let attrs = russh_sftp::client::fs::Metadata {
                permissions: Some(mode),
                ..Default::default()
            };
            let _ = sftp.set_metadata(remote, attrs).await;
        }
    }
    progress(done, total);
    Ok(())
}

pub async fn upload_tree(
    sftp: &SftpSession,
    local: &str,
    remote_dest: &str,
    mut cancel: Option<&mut oneshot::Receiver<()>>,
    progress: &mut (dyn FnMut(u64, u64) + Send),
) -> Result<(), String> {
    let mut tree: Vec<(PathBuf, String, u64)> = Vec::new();
    collect_local_tree(Path::new(local), "", &mut tree)?;
    let total: u64 = tree.iter().map(|f| f.2).sum();
    remote_mkdir_p(sftp, remote_dest).await?;
    let mut base_done: u64 = 0;
    for (lp, rel, size) in tree {
        if let Some(c) = cancel.as_mut() {
            if tokio::time::timeout(std::time::Duration::ZERO, &mut *c).await.is_ok() {
                return Err("已取消".to_string());
            }
        }
        if let Some(pos) = rel.rfind('/') {
            remote_mkdir_p(sftp, &join_posix(remote_dest, &rel[..pos])).await?;
        }
        let lp = lp.to_string_lossy().into_owned();
        let rf = join_posix(remote_dest, &rel);
        let b = base_done;
        let mut prog = |d: u64, _t: u64| progress(b + d, total);
        match cancel.as_mut() {
            Some(c) => upload_core(sftp, &lp, &rf, Some(&mut *c), &mut prog).await,
            None => upload_core(sftp, &lp, &rf, None, &mut prog).await,
        }
        .map_err(|e| if e == "已取消" { e } else { format!("{rel}: {e}") })?;
        base_done += size;
    }
    progress(base_done, total);
    Ok(())
}

pub async fn download_tree(
    sftp: &SftpSession,
    remote: &str,
    local_dest: &str,
    mut cancel: Option<&mut oneshot::Receiver<()>>,
    progress: &mut (dyn FnMut(u64, u64) + Send),
) -> Result<(), String> {
    let mut tree: Vec<(String, String, u64)> = Vec::new();
    collect_remote_tree(sftp, remote.to_string(), String::new(), &mut tree).await?;
    let total: u64 = tree.iter().map(|f| f.2).sum();
    tokio::fs::create_dir_all(local_dest).await.map_err(|e| format!("创建本地目录失败: {e}"))?;
    let mut base_done: u64 = 0;
    for (rp, rel, size) in tree {
        if rel.split('/').any(|c| c == "..") {
            continue; // 防目录穿越
        }
        if let Some(c) = cancel.as_mut() {
            if tokio::time::timeout(std::time::Duration::ZERO, &mut *c).await.is_ok() {
                return Err("已取消".to_string());
            }
        }
        let mut lp = PathBuf::from(local_dest);
        for c in rel.split('/') {
            lp.push(c);
        }
        if let Some(parent) = lp.parent() {
            let _ = tokio::fs::create_dir_all(parent).await;
        }
        let lps = lp.to_string_lossy().into_owned();
        let b = base_done;
        let mut prog = |d: u64, _t: u64| progress(b + d, total);
        match cancel.as_mut() {
            Some(c) => download_core(sftp, &rp, &lps, Some(&mut *c), &mut prog).await,
            None => download_core(sftp, &rp, &lps, None, &mut prog).await,
        }
        .map_err(|e| if e == "已取消" { e } else { format!("{rel}: {e}") })?;
        base_done += size;
    }
    progress(base_done, total);
    Ok(())
}

async fn upload_one(app: &AppHandle, sftp: &SftpSession, local: &str, remote: &str, transfer_id: &str, mut cancel: oneshot::Receiver<()>) -> Result<(), String> {
    let id = transfer_id.to_string();
    let is_dir = tokio::fs::metadata(local).await.map(|m| m.is_dir()).unwrap_or(false);
    let mut prog = |done: u64, total: u64| {
        let _ = app.emit("sftp-progress", ProgressPayload { id: id.clone(), done, total });
    };
    if is_dir {
        upload_tree(sftp, local, remote, Some(&mut cancel), &mut prog).await
    } else {
        upload_core(sftp, local, remote, Some(&mut cancel), &mut prog).await
    }
}

pub async fn download_core(
    sftp: &SftpSession,
    remote: &str,
    local: &str,
    mut cancel: Option<&mut oneshot::Receiver<()>>,
    progress: &mut (dyn FnMut(u64, u64) + Send),
) -> Result<(), String> {
    let meta = sftp.metadata(remote).await.map_err(|e| format!("远端 stat 失败: {e}"))?;
    let total = meta.size.unwrap_or(0);
    let mut rf = sftp.open(remote).await.map_err(|e| format!("打开远端文件失败: {e}"))?;
    let parent = Path::new(local).parent().map(PathBuf::from);
    if let Some(p) = parent {
        let _ = tokio::fs::create_dir_all(p).await;
    }
    let mut lf = tokio::fs::File::create(local).await.map_err(|e| format!("创建本地文件失败: {e}"))?;
    let mut buf = vec![0u8; CHUNK];
    let mut done: u64 = 0;
    let mut last_emit = std::time::Instant::now();
    loop {
        if let Some(c) = cancel.as_mut() {
            if tokio::time::timeout(std::time::Duration::ZERO, &mut *c).await.is_ok() {
                return Err("已取消".to_string());
            }
        }
        let n = rf.read(&mut buf).await.map_err(|e| format!("远端读取失败: {e}"))?;
        if n == 0 {
            break;
        }
        lf.write_all(&buf[..n]).await.map_err(|e| format!("本地写入失败: {e}"))?;
        done += n as u64;
        if last_emit.elapsed().as_millis() >= 100 {
            last_emit = std::time::Instant::now();
            progress(done, total);
        }
    }
    lf.flush().await.map_err(|e| e.to_string())?;
    // 保留远端权限位（否则下载下来的可执行文件会变成非可执行）
    if let Some(mode) = meta.permissions {
        unix_perm::apply(local, mode);
    }
    progress(done, total);
    Ok(())
}

async fn download_one(app: &AppHandle, sftp: &SftpSession, remote: &str, local: &str, transfer_id: &str, mut cancel: oneshot::Receiver<()>) -> Result<(), String> {
    let id = transfer_id.to_string();
    let meta = sftp.metadata(remote).await.map_err(|e| format!("远端 stat 失败: {e}"))?;
    let mut prog = |done: u64, total: u64| {
        let _ = app.emit("sftp-progress", ProgressPayload { id: id.clone(), done, total });
    };
    if meta.is_dir() {
        download_tree(sftp, remote, local, Some(&mut cancel), &mut prog).await
    } else {
        download_core(sftp, remote, local, Some(&mut cancel), &mut prog).await
    }
}

// ---------- 远端文件预览 ----------

fn ext_lower(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => ext.to_ascii_lowercase(),
        _ => String::new(),
    }
}

fn bom_encoding(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(&[0xff, 0xfe]) {
        Some("utf-16le")
    } else if head.starts_with(&[0xfe, 0xff]) {
        Some("utf-16be")
    } else {
        None
    }
}

/// 图片识别以魔数为准；扩展名只在魔数较弱（BMP/SVG）时作辅助。
fn image_mime(path: &str, head: &[u8]) -> Option<&'static str> {
    if head.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("image/png");
    }
    if head.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if head.starts_with(&[0x00, 0x00, 0x01, 0x00]) {
        return Some("image/x-icon");
    }
    if head.len() >= 12 && &head[4..8] == b"ftyp" {
        let brand = &head[8..12];
        if brand == b"avif" || brand == b"avis" {
            return Some("image/avif");
        }
    }
    let ext = ext_lower(path);
    // "BM" 只有两字节，纯文本也可能以它开头，必须扩展名同时是 bmp
    if ext == "bmp" && head.starts_with(b"BM") {
        return Some("image/bmp");
    }
    if ext == "svg" {
        let body = if head.starts_with(&[0xef, 0xbb, 0xbf]) { &head[3..] } else { head };
        if body.first() == Some(&b'<') {
            return Some("image/svg+xml");
        }
    }
    None
}

fn looks_binary(head: &[u8]) -> bool {
    // UTF-16 文本天然含 NUL，先看 BOM
    if bom_encoding(head).is_some() {
        return false;
    }
    head.contains(&0u8)
}

/// 截断可能切在多字节 UTF-8 中间；回退到最后一个完整字符边界。
fn trim_incomplete_utf8(buf: &mut Vec<u8>) {
    if let Err(e) = std::str::from_utf8(buf) {
        if e.error_len().is_none() {
            buf.truncate(e.valid_up_to());
        }
    }
}

/// 把剩余内容读进 `buf`，总长不超过 `limit`；返回是否还有更多数据。
async fn read_up_to(
    mut rf: russh_sftp::client::fs::File,
    buf: &mut Vec<u8>,
    limit: u64,
) -> Result<bool, String> {
    if buf.len() as u64 > limit {
        buf.truncate(limit as usize);
        return Ok(true);
    }
    let remaining = limit + 1 - buf.len() as u64;
    let mut t = rf.take(remaining);
    t.read_to_end(buf).await.map_err(|e| format!("远端读取失败: {e}"))?;
    if buf.len() as u64 > limit {
        buf.truncate(limit as usize);
        Ok(true)
    } else {
        Ok(false)
    }
}

fn preview_payload(
    kind: &str,
    data: Vec<u8>,
    mime: Option<&str>,
    size: Option<u64>,
    mtime: u64,
    mode: Option<u32>,
    truncated: bool,
    encoding_hint: Option<&str>,
) -> PreviewPayload {
    PreviewPayload {
        kind: kind.to_string(),
        data: if data.is_empty() { String::new() } else { B64.encode(data) },
        mime: mime.map(str::to_string),
        size,
        mtime,
        mode,
        truncated,
        encoding_hint: encoding_hint.map(str::to_string),
    }
}

pub async fn preview_core(sftp: &SftpSession, path: &str) -> Result<PreviewPayload, String> {
    let meta = sftp.metadata(path).await.map_err(|e| format!("远端 stat 失败: {e}"))?;
    if meta.is_dir() {
        return Err("目录不能预览".to_string());
    }
    let size = meta.size;
    let mtime = meta.mtime.unwrap_or(0) as u64;
    let mode = meta.permissions.map(|p| p & 0o7777);
    let mut rf = sftp.open(path).await.map_err(|e| format!("打开远端文件失败: {e}"))?;

    let mut head = vec![0u8; PREVIEW_SNIFF_BYTES];
    let mut n = 0usize;
    while n < PREVIEW_SNIFF_BYTES {
        let read = rf.read(&mut head[n..]).await.map_err(|e| format!("远端读取失败: {e}"))?;
        if read == 0 {
            break;
        }
        n += read;
    }
    head.truncate(n);

    if let Some(mime) = image_mime(path, &head) {
        if size.map(|s| s > PREVIEW_IMAGE_BYTES).unwrap_or(false) {
            return Ok(preview_payload("too_large", Vec::new(), None, size, mtime, mode, false, None));
        }
        let mut data = head;
        if read_up_to(rf, &mut data, PREVIEW_IMAGE_BYTES).await? {
            return Ok(preview_payload("too_large", Vec::new(), None, size, mtime, mode, false, None));
        }
        return Ok(preview_payload("image", data, Some(mime), size, mtime, mode, false, None));
    }

    if looks_binary(&head) {
        return Ok(preview_payload("binary", Vec::new(), None, size, mtime, mode, false, None));
    }

    let hint = bom_encoding(&head);
    let mut data = head;
    let truncated = read_up_to(rf, &mut data, PREVIEW_TEXT_BYTES).await?;
    if truncated {
        if hint.is_some() {
            if data.len() % 2 != 0 {
                data.pop();
            }
        } else {
            trim_incomplete_utf8(&mut data);
        }
    }
    Ok(preview_payload("text", data, None, size, mtime, mode, truncated, hint))
}

/// 把前端编辑后的文本按指定编码编码回字节。legacy 编码由 encoding_rs 处理，
/// 出现无法表示的字符时直接报错，避免静默替换成 &#…; 或问号。
fn encode_text(text: &str, encoding: &str, bom: bool) -> Result<Vec<u8>, String> {
    match encoding {
        "utf-8" => {
            let mut out = Vec::with_capacity(text.len() + 3);
            if bom {
                out.extend_from_slice(&[0xef, 0xbb, 0xbf]);
            }
            out.extend_from_slice(text.as_bytes());
            Ok(out)
        }
        "utf-16le" | "utf-16be" => {
            let le = encoding == "utf-16le";
            let mut out = Vec::with_capacity(text.len() * 2 + 2);
            if bom {
                let prefix: [u8; 2] = if le { [0xff, 0xfe] } else { [0xfe, 0xff] };
                out.extend_from_slice(&prefix);
            }
            for u in text.encode_utf16() {
                let b = if le { u.to_le_bytes() } else { u.to_be_bytes() };
                out.extend_from_slice(&b);
            }
            Ok(out)
        }
        _ => {
            let enc = encoding_rs::Encoding::for_label(encoding.as_bytes())
                .ok_or_else(|| format!("不支持的编码: {encoding}"))?;
            let (out, _, had_errors) = enc.encode(text);
            if had_errors {
                return Err(format!("所选编码 {encoding} 无法表示部分字符，请改用 UTF-8 或 GB18030"));
            }
            Ok(out.into_owned())
        }
    }
}

/// 覆盖写入远端文本文件；`expect_mtime/expect_size` 是读取预览时的快照，
/// 不一致且未 `force` 时返回冲突，交由前端决定覆盖还是重新加载。
pub async fn save_text_core(
    sftp: &SftpSession,
    path: &str,
    data: Vec<u8>,
    expect_mtime: u64,
    expect_size: u64,
    force: bool,
) -> Result<SaveOutcome, String> {
    if data.len() > MAX_SAVE_BYTES {
        return Err("文件过大（上限 4 MiB），无法在应用内保存".to_string());
    }
    let meta = sftp.metadata(path).await.map_err(|e| format!("远端 stat 失败: {e}"))?;
    if meta.is_dir() {
        return Err("目录不能写入".to_string());
    }
    let mtime = meta.mtime.unwrap_or(0) as u64;
    let size = meta.size.unwrap_or(0);
    if !force && (mtime != expect_mtime || size != expect_size) {
        return Ok(SaveOutcome { conflict: true, size, mtime });
    }
    let mode = meta.permissions.map(|p| p & 0o7777);
    let mut f = sftp.create(path).await.map_err(|e| format!("打开远端文件失败: {e}"))?;
    f.write_all(&data).await.map_err(|e| format!("远端写入失败: {e}"))?;
    f.flush().await.map_err(|e| e.to_string())?;
    f.close().await.map_err(|e| e.to_string())?;
    // create 对已存在文件会保留权限；若期间文件被删/重建，这里尽量恢复原权限
    if let Some(mode) = mode {
        let attrs = russh_sftp::client::fs::Metadata { permissions: Some(mode), ..Default::default() };
        let _ = sftp.set_metadata(path, attrs).await;
    }
    let meta = sftp.metadata(path).await.map_err(|e| format!("远端 stat 失败: {e}"))?;
    Ok(SaveOutcome {
        conflict: false,
        size: meta.size.unwrap_or(0),
        mtime: meta.mtime.unwrap_or(0) as u64,
    })
}

// ---------- 远端搜索 ----------

/// 按完整路径定位：返回 canonical 路径、显示名、是否目录
pub async fn stat_core(sftp: &SftpSession, path: &str) -> Result<PathInfo, String> {
    let canon = sftp
        .canonicalize(path)
        .await
        .map_err(|e| format!("路径不存在或无法访问: {e}"))?;
    let meta = sftp
        .metadata(&canon)
        .await
        .map_err(|e| format!("路径不存在或无法访问: {e}"))?;
    let trimmed = canon.trim_end_matches('/');
    let name = trimmed
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("/")
        .to_string();
    Ok(PathInfo { path: canon, name, is_dir: meta.is_dir() })
}

fn parse_filter_patterns(filter: &str) -> Vec<String> {
    filter
        .split(',')
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

/// 单引号包裹；内部单引号按 POSIX shell 规则转义
fn shell_quote(s: &str) -> String {
    if s.is_empty() {
        "''".to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// find -name 的 glob 字面量转义
fn glob_escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if matches!(c, '\\' | '*' | '?' | '[' | ']') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// fd / rg 的正则字面量转义
fn regex_escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if matches!(c, '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn basename_of(path: &str) -> String {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("/")
        .to_string()
}

fn make_snippet(line: &str) -> String {
    let clean: String = line
        .chars()
        .map(|c| if c.is_control() && c != '\t' { ' ' } else { c })
        .collect();
    let mut s = clean.trim().to_string();
    if s.chars().count() > 200 {
        s = s.chars().take(200).collect::<String>() + "…";
    }
    s
}

fn filename_tools_hint() -> String {
    concat!(
        "远端未找到 fd 或 find，无法按文件名搜索。\n",
        "请安装后重试：\n",
        "Debian/Ubuntu: sudo apt install findutils fd-find（可执行名可能是 fdfind）\n",
        "CentOS/RHEL: sudo dnf install findutils fd-find\n",
        "Alpine: sudo apk add findutils fd\n",
        "macOS: brew install findutils fd（GNU find 为 gfind）"
    )
    .to_string()
}

fn content_tools_hint() -> String {
    concat!(
        "远端未找到 ripgrep 或 grep，无法搜索文件内容。\n",
        "请安装后重试（推荐 ripgrep，速度和编码支持更好）：\n",
        "Debian/Ubuntu: sudo apt install ripgrep grep\n",
        "CentOS/RHEL: sudo dnf install ripgrep grep\n",
        "Alpine: sudo apk add ripgrep grep\n",
        "macOS: brew install ripgrep grep"
    )
    .to_string()
}

fn need_rg_hint(encoding: &str) -> String {
    format!(
        "按 {encoding} 搜索需要 ripgrep（grep 回退仅支持 UTF-8）。\n请安装：\nDebian/Ubuntu: sudo apt install ripgrep\nCentOS/RHEL: sudo dnf install ripgrep\nAlpine: sudo apk add ripgrep\nmacOS: brew install ripgrep"
    )
}

const EXEC_MAX_STDOUT: usize = 8 * 1024 * 1024;
const EXEC_MAX_STDERR: usize = 64 * 1024;
/// 一次提交最多展示的改动文件数：超大提交（初始导入等）不把 WebView 卡死
const GIT_MAX_FILES: usize = 1000;
/// 单次 diff 送往前端的最大字节数
const GIT_DIFF_MAX_BYTES: usize = 2 * 1024 * 1024;
/// diff 的上下文行数：取一个足够大的值，让比较能看到完整文件而不是只显示改动片段
const GIT_DIFF_CONTEXT: usize = 1_000_000;

struct ExecResult {
    stdout: Vec<u8>,
    stderr: String,
    code: i32,
    cancelled: bool,
    truncated: bool,
}

async fn exec_capture<H>(
    handle: &russh::client::Handle<H>,
    command: &str,
    cancel: &AtomicBool,
) -> Result<ExecResult, String>
where
    H: russh::client::Handler + Send + Sync,
{
    let mut channel = handle
        .channel_open_session()
        .await
        .map_err(|e| format!("远端无法执行命令（可能只开放 SFTP）: {e}"))?;
    channel
        .exec(true, command)
        .await
        .map_err(|e| format!("远端拒绝执行命令: {e}"))?;

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut code: Option<i32> = None;
    let mut cancelled = false;
    let mut truncated = false;
    loop {
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            let _ = channel.close().await;
            break;
        }
        match tokio::time::timeout(std::time::Duration::from_millis(250), channel.wait()).await {
            Ok(Some(msg)) => match msg {
                russh::ChannelMsg::Data { data } => {
                    let room = EXEC_MAX_STDOUT.saturating_sub(stdout.len());
                    if data.len() > room {
                        stdout.extend_from_slice(&data[..room]);
                        truncated = true;
                        let _ = channel.close().await;
                        break;
                    }
                    stdout.extend_from_slice(&data);
                }
                russh::ChannelMsg::ExtendedData { data, ext } if ext == 1 => {
                    if stderr.len() < EXEC_MAX_STDERR {
                        let room = EXEC_MAX_STDERR - stderr.len();
                        stderr.extend_from_slice(&data[..data.len().min(room)]);
                    }
                }
                russh::ChannelMsg::ExitStatus { exit_status } => code = Some(exit_status as i32),
                russh::ChannelMsg::Close => break,
                _ => {}
            },
            Ok(None) => break,
            Err(_) => {}
        }
    }
    Ok(ExecResult {
        stdout,
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        code: code.unwrap_or(0),
        cancelled,
        truncated,
    })
}

fn json_text(v: &serde_json::Value) -> Option<String> {
    if let Some(s) = v.get("text").and_then(|x| x.as_str()) {
        return Some(s.to_string());
    }
    if let Some(b) = v.get("bytes").and_then(|x| x.as_str()) {
        if let Ok(bytes) = B64.decode(b) {
            return Some(String::from_utf8_lossy(&bytes).into_owned());
        }
    }
    None
}

fn parse_rg_output(data: &[u8]) -> (Vec<SearchHit>, bool) {
    let mut hits = Vec::new();
    let mut truncated = false;
    for line in data.split(|&b| b == b'\n') {
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(line) else {
            continue;
        };
        if v.get("type").and_then(|x| x.as_str()) != Some("match") {
            continue;
        }
        let Some(d) = v.get("data") else { continue };
        let Some(path) = d.get("path").and_then(json_text) else { continue };
        let Some(line_no) = d.get("line_number").and_then(|x| x.as_u64()) else { continue };
        let text = d.get("lines").and_then(json_text).unwrap_or_default();
        hits.push(SearchHit {
            path: path.clone(),
            name: basename_of(&path),
            size: 0,
            line: Some(line_no as u32),
            snippet: Some(make_snippet(text.trim_end_matches('\n'))),
        });
        if hits.len() >= SEARCH_MAX_HITS {
            truncated = true;
            break;
        }
    }
    (hits, truncated)
}

/// 解析 GNU grep -Z 输出：path\0line:text\n
fn parse_grep_output(data: &[u8]) -> (Vec<SearchHit>, bool) {
    let mut hits = Vec::new();
    let mut truncated = false;
    let mut i = 0usize;
    while i < data.len() {
        let Some(nul_rel) = data[i..].iter().position(|&b| b == 0) else { break };
        let nul = i + nul_rel;
        let path_bytes = &data[i..nul];
        if path_bytes.is_empty() {
            i = nul + 1;
            continue;
        }
        let path = String::from_utf8_lossy(path_bytes).into_owned();
        let text_start_off = nul + 1;
        let Some(colon_rel) = data[text_start_off..].iter().position(|&b| b == b':') else { break };
        let colon = text_start_off + colon_rel;
        let line_str = String::from_utf8_lossy(&data[text_start_off..colon]).trim().to_string();
        let Ok(line) = line_str.parse::<u32>() else { break };
        let content_start = colon + 1;
        let (content, next) = match data[content_start..].iter().position(|&b| b == b'\n') {
            Some(nl_rel) => (&data[content_start..content_start + nl_rel], content_start + nl_rel + 1),
            None => (&data[content_start..], data.len()),
        };
        hits.push(SearchHit {
            path: path.clone(),
            name: basename_of(&path),
            size: 0,
            line: Some(line),
            snippet: Some(make_snippet(&String::from_utf8_lossy(content))),
        });
        if hits.len() >= SEARCH_MAX_HITS {
            truncated = true;
            break;
        }
        i = next;
    }
    (hits, truncated)
}

/// 远端 find/fd 按文件名搜索。find/fd 缺失时返回安装提示，不再本地遍历。
pub async fn search_files_exec<H>(
    sftp: &SftpSession,
    handle: &russh::client::Handle<H>,
    root: &str,
    query: &str,
    case_sensitive: bool,
    whole_match: bool,
    recursive: bool,
    cancel: &AtomicBool,
) -> Result<SearchOutcome, String>
where
    H: russh::client::Handler + Send + Sync,
{
    let q = query.trim();
    if q.is_empty() {
        return Err("搜索内容不能为空".to_string());
    }
    if q.contains('\0') {
        return Err("搜索内容包含非法字符".to_string());
    }
    let root = sftp
        .canonicalize(root)
        .await
        .map_err(|e| format!("搜索路径不可访问: {e}"))?;
    let meta = sftp
        .metadata(&root)
        .await
        .map_err(|e| format!("搜索路径不可访问: {e}"))?;
    if !meta.is_dir() {
        return Err("搜索路径必须是目录".to_string());
    }
    let depth = if recursive { SEARCH_MAX_DEPTH } else { 1 };
    let fd_case = if case_sensitive { "--case-sensitive" } else { "--ignore-case" };
    let fd_pattern = if whole_match {
        format!("^{}$", regex_escape(q))
    } else {
        regex_escape(q)
    };
    let fd_args = format!(
        "--type f --color=never --absolute-path --print0 --hidden --no-ignore --max-depth {} {} -- {} {}",
        depth,
        fd_case,
        shell_quote(&fd_pattern),
        shell_quote(&root)
    );
    let glob = if whole_match {
        glob_escape(q)
    } else {
        format!("*{}*", glob_escape(q))
    };
    let name_flag = if case_sensitive { "-name" } else { "-iname" };
    let find_args = format!(
        "{} -maxdepth {} -type f {} {} -print0",
        shell_quote(&root),
        depth,
        name_flag,
        shell_quote(&glob)
    );
    let script = format!(
        "fd_bin=''; if command -v fd >/dev/null 2>&1; then fd_bin=fd; elif command -v fdfind >/dev/null 2>&1; then fd_bin=fdfind; fi; find_bin=''; if command -v gfind >/dev/null 2>&1; then find_bin=gfind; elif command -v find >/dev/null 2>&1; then find_bin=find; fi; if [ -n \"$fd_bin\" ]; then \"$fd_bin\" {fd_args}; elif [ -n \"$find_bin\" ]; then \"$find_bin\" {find_args}; else printf '%s\\n' '__LTERM_MISSING_FILENAME_TOOLS__' >&2; exit 127; fi"
    );
    let out = exec_capture(handle, &script, cancel).await?;
    if out.stderr.contains("__LTERM_MISSING_FILENAME_TOOLS__") {
        return Err(filename_tools_hint());
    }
    if out.code != 0 && out.stdout.is_empty() && !out.cancelled {
        let detail = if out.stderr.trim().is_empty() {
            format!("退出码 {}", out.code)
        } else {
            out.stderr.trim().to_string()
        };
        return Err(format!("远端搜索失败（需要 POSIX shell 和 fd/find）：{detail}"));
    }

    let mut parts: Vec<&[u8]> = out.stdout.split(|&b| b == 0).collect();
    if out.truncated && out.stdout.last() != Some(&0) {
        parts.pop();
    }
    let mut hits = Vec::new();
    let mut truncated = out.truncated;
    for part in parts {
        if part.is_empty() {
            continue;
        }
        let path = String::from_utf8_lossy(part).into_owned();
        hits.push(SearchHit {
            path: path.clone(),
            name: basename_of(&path),
            size: 0,
            line: None,
            snippet: None,
        });
        if hits.len() >= SEARCH_MAX_HITS {
            truncated = true;
            break;
        }
    }
    hits.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(SearchOutcome {
        hits,
        truncated,
        cancelled: out.cancelled,
        scanned: 0,
        skipped: 0,
    })
}

/// 远端 rg/grep 搜索文本内容。rg 优先；没有 rg 时 grep 仅支持 UTF-8。
pub async fn search_text_exec<H>(
    sftp: &SftpSession,
    handle: &russh::client::Handle<H>,
    root: &str,
    query: &str,
    filter: &str,
    include_binary: bool,
    case_sensitive: bool,
    whole_match: bool,
    encoding: &str,
    recursive: bool,
    cancel: &AtomicBool,
) -> Result<SearchOutcome, String>
where
    H: russh::client::Handler + Send + Sync,
{
    let q = query.trim();
    if q.is_empty() {
        return Err("搜索内容不能为空".to_string());
    }
    if q.contains('\0') {
        return Err("搜索内容包含非法字符".to_string());
    }
    encoding_rs::Encoding::for_label(encoding.as_bytes())
        .ok_or_else(|| format!("不支持的编码: {encoding}"))?;
    let root = sftp
        .canonicalize(root)
        .await
        .map_err(|e| format!("搜索路径不可访问: {e}"))?;
    let meta = sftp
        .metadata(&root)
        .await
        .map_err(|e| format!("搜索路径不可访问: {e}"))?;
    if !meta.is_dir() {
        return Err("搜索路径必须是目录".to_string());
    }
    let depth = if recursive { SEARCH_MAX_DEPTH } else { 1 };
    let pats = parse_filter_patterns(filter);
    let mut globs = String::new();
    for p in &pats {
        globs.push_str(" --iglob ");
        globs.push_str(&shell_quote(p));
    }
    let case_flag = if case_sensitive { "--case-sensitive" } else { "--ignore-case" };
    let (rg_pattern, rg_whole) = if whole_match {
        (regex_escape(q), "--word-regexp")
    } else {
        (q.to_string(), "--fixed-strings")
    };
    let text_flag = if include_binary { "--text" } else { "" };
    let rg_cmd = format!(
        "printf '%s\\n' __LTERM_RG__; rg --json --no-config --color=never --hidden --no-ignore --max-depth {} --max-count {} {} {} {} --encoding {} {} -- {} {}",
        depth,
        SEARCH_MAX_MATCHES_PER_FILE,
        rg_whole,
        case_flag,
        text_flag,
        shell_quote(encoding),
        globs,
        shell_quote(&rg_pattern),
        shell_quote(&root)
    );

    let utf8 = encoding.eq_ignore_ascii_case("utf-8") || encoding.eq_ignore_ascii_case("utf8");
    let grep_cmd = if utf8 {
        let rec = if recursive { "-r" } else { "-d skip" };
        let bin = if include_binary { "-a" } else { "-I" };
        let whole = if whole_match { "-w" } else { "" };
        let case = if case_sensitive { "" } else { "-i" };
        let mut includes = String::new();
        for p in &pats {
            includes.push_str(" --include=");
            includes.push_str(&shell_quote(p));
        }
        format!(
            "printf '%s\\n' __LTERM_GREP__; grep {} -HnZ -F {} {} {} --max-count={} {} -- {} {}",
            rec,
            bin,
            case,
            whole,
            SEARCH_MAX_MATCHES_PER_FILE,
            includes,
            shell_quote(q),
            shell_quote(&root)
        )
    } else {
        String::new()
    };
    let script = if utf8 {
        format!(
            "if command -v rg >/dev/null 2>&1; then {rg_cmd}; elif command -v grep >/dev/null 2>&1; then {grep_cmd}; else printf '%s\\n' '__LTERM_MISSING_CONTENT_TOOLS__' >&2; exit 127; fi"
        )
    } else {
        format!(
            "if command -v rg >/dev/null 2>&1; then {rg_cmd}; else printf '%s\\n' '__LTERM_NEED_RG__' >&2; exit 3; fi"
        )
    };
    let out = exec_capture(handle, &script, cancel).await?;
    if out.stderr.contains("__LTERM_MISSING_CONTENT_TOOLS__") {
        return Err(content_tools_hint());
    }
    if out.stderr.contains("__LTERM_NEED_RG__") {
        return Err(need_rg_hint(encoding));
    }

    let (backend, payload) = if let Some(rest) = out.stdout.strip_prefix(b"__LTERM_RG__\n") {
        ("rg", rest)
    } else if let Some(rest) = out.stdout.strip_prefix(b"__LTERM_GREP__\n") {
        ("grep", rest)
    } else {
        ("", &out.stdout[..])
    };
    if backend.is_empty() {
        if out.code != 0 && !out.cancelled {
            let detail = if out.stderr.trim().is_empty() {
                format!("退出码 {}", out.code)
            } else {
                out.stderr.trim().to_string()
            };
            return Err(format!("远端搜索失败（需要 POSIX shell 和 rg/grep）：{detail}"));
        }
        return Ok(SearchOutcome {
            hits: Vec::new(),
            truncated: out.truncated,
            cancelled: out.cancelled,
            scanned: 0,
            skipped: 0,
        });
    }

    let (mut hits, parser_truncated) = if backend == "rg" {
        parse_rg_output(payload)
    } else {
        parse_grep_output(payload)
    };
    let truncated = out.truncated || parser_truncated;
    if hits.is_empty() && out.code == 2 && !out.cancelled && !out.stderr.trim().is_empty() {
        return Err(out.stderr.trim().to_string());
    }
    hits.sort_by(|a, b| a.path.cmp(&b.path).then(a.line.cmp(&b.line)));
    Ok(SearchOutcome {
        hits,
        truncated,
        cancelled: out.cancelled,
        scanned: 0,
        skipped: 0,
    })
}

// ---------- Git（在远端仓库执行） ----------

fn git_missing_hint() -> String {
    concat!(
        "远端未找到 git，无法查看提交记录。\n",
        "请安装后重试：\n",
        "Debian/Ubuntu: sudo apt install git\n",
        "CentOS/RHEL: sudo dnf install git\n",
        "Alpine: sudo apk add git\n",
        "macOS: brew install git"
    )
    .to_string()
}

fn is_missing_git(out: &ExecResult) -> bool {
    out.code == 127
        || out.stderr.contains("git: not found")
        || out.stderr.contains("git: command not found")
}

/// 把仓库内的绝对路径转成 git 需要的相对路径
fn git_rel(root: &str, path: &str) -> Result<String, String> {
    let root = root.trim_end_matches('/');
    match path.strip_prefix(root).and_then(|s| s.strip_prefix('/')) {
        Some(s) if !s.is_empty() => Ok(s.to_string()),
        _ => Err(format!("路径不在 Git 仓库内: {path}")),
    }
}

/// 版本标识只接受 hash；带空白/控制字符或以 - 开头的值一律拒绝，避免当成 git 选项
fn check_rev(rev: &str) -> Result<(), String> {
    if rev.is_empty() || rev.starts_with('-') || rev.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("非法的版本标识".to_string());
    }
    Ok(())
}

fn git_cmd(root: &str, args: &str) -> String {
    format!(
        "env GIT_PAGER=cat GIT_TERMINAL_PROMPT=0 LC_ALL=C git --no-pager -C {} -c core.quotepath=false {}",
        shell_quote(root),
        args
    )
}

/// 按 UTF-8 字符边界截断，返回 (文本, 是否发生了截断)
fn truncate_text(mut s: String, max: usize) -> (String, bool) {
    if s.len() <= max {
        return (s, false);
    }
    let cut = (0..=max).rev().find(|&i| s.is_char_boundary(i)).unwrap_or(0);
    s.truncate(cut);
    (s, true)
}

async fn git_exec<H>(
    handle: &russh::client::Handle<H>,
    root: &str,
    args: &str,
) -> Result<ExecResult, String>
where
    H: russh::client::Handler + Send + Sync,
{
    let cancel = AtomicBool::new(false);
    let out = exec_capture(handle, &git_cmd(root, args), &cancel).await?;
    if is_missing_git(&out) {
        return Err(git_missing_hint());
    }
    Ok(out)
}

pub async fn git_info_exec<H>(
    handle: &russh::client::Handle<H>,
    dir: &str,
) -> Result<GitRepoInfo, String>
where
    H: russh::client::Handler + Send + Sync,
{
    let cancel = AtomicBool::new(false);
    let cmd = format!(
        "env LC_ALL=C git --no-pager -C {} rev-parse --show-toplevel",
        shell_quote(dir)
    );
    let out = exec_capture(handle, &cmd, &cancel).await?;
    if is_missing_git(&out) {
        return Err(git_missing_hint());
    }
    let not_repo = GitRepoInfo { is_repo: false, root: String::new(), branch: String::new() };
    if out.code != 0 {
        let msg = out.stderr.trim();
        // 普通目录与「可疑所有权」等错误要区分：前者只是没开 Git，后者值得提示用户
        if msg.is_empty() || msg.contains("not a git repository") {
            return Ok(not_repo);
        }
        return Err(format!("检测 Git 仓库失败：{msg}"));
    }
    let root = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if root.is_empty() {
        return Ok(not_repo);
    }
    let b = git_exec(handle, &root, "symbolic-ref --short -q HEAD || rev-parse --short HEAD").await?;
    let branch = if b.code == 0 { String::from_utf8_lossy(&b.stdout).trim().to_string() } else { String::new() };
    Ok(GitRepoInfo { is_repo: true, root, branch })
}

pub async fn git_log_exec<H>(
    handle: &russh::client::Handle<H>,
    root: &str,
    path: Option<&str>,
    follow: bool,
    limit: u32,
    skip: u32,
) -> Result<Vec<GitCommit>, String>
where
    H: russh::client::Handler + Send + Sync,
{
    let limit = limit.clamp(1, 300);
    let mut args = format!(
        "log --branches --tags --remotes HEAD --topo-order --no-color --format=%H%x1f%h%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%s%x1f%D%x1f%B%x1e --max-count={limit}"
    );
    if skip > 0 {
        args.push_str(&format!(" --skip={skip}"));
    }
    if let Some(p) = path {
        let rel = git_rel(root, p)?;
        if follow {
            args.push_str(" --follow");
        }
        args.push_str(&format!(" -- {}", shell_quote(&rel)));
    }
    let out = git_exec(handle, root, &args).await?;
    if out.code != 0 {
        let detail = if out.stderr.trim().is_empty() {
            format!("退出码 {}", out.code)
        } else {
            out.stderr.trim().to_string()
        };
        return Err(format!("读取 git 日志失败：{detail}"));
    }
    Ok(parse_git_log(&out.stdout))
}

fn parse_git_log(data: &[u8]) -> Vec<GitCommit> {
    let text = String::from_utf8_lossy(data);
    let mut out = Vec::new();
    for rec in text.split('\x1e') {
        let rec = rec.trim_matches('\n');
        if rec.is_empty() {
            continue;
        }
        let mut f = rec.splitn(9, '\x1f');
        let hash = f.next().unwrap_or("").trim();
        if hash.is_empty() {
            continue;
        }
        let short = f.next().unwrap_or("").trim().to_string();
        let parents = f
            .next()
            .unwrap_or("")
            .split_whitespace()
            .map(|s| s.to_string())
            .collect();
        let author = f.next().unwrap_or("").trim().to_string();
        let email = f.next().unwrap_or("").trim().to_string();
        let time = f.next().unwrap_or("").trim().parse::<u64>().unwrap_or(0);
        let subject = f.next().unwrap_or("").trim().to_string();
        let refs = f
            .next()
            .unwrap_or("")
            .split(',')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect();
        let message = f.next().unwrap_or("").trim_end().to_string();
        out.push(GitCommit {
            hash: hash.to_string(),
            short,
            parents,
            author,
            email,
            time,
            subject,
            refs,
            message,
        });
    }
    out
}

pub async fn git_files_exec<H>(
    handle: &russh::client::Handle<H>,
    root: &str,
    rev: &str,
) -> Result<GitCommitFiles, String>
where
    H: russh::client::Handler + Send + Sync,
{
    check_rev(rev)?;
    // show --first-parent：合并提交按第一父提交展示改动；根提交也能列出全部新增文件
    let args = format!(
        "show --no-color --format= --name-status -M --first-parent {} --",
        shell_quote(rev)
    );
    let out = git_exec(handle, root, &args).await?;
    if out.code != 0 {
        let detail = if out.stderr.trim().is_empty() {
            format!("退出码 {}", out.code)
        } else {
            out.stderr.trim().to_string()
        };
        return Err(format!("读取提交文件列表失败：{detail}"));
    }
    // 超大提交只保留前 GIT_MAX_FILES 个文件，避免前端一次渲染十万行
    let files = parse_name_status(&out.stdout);
    let truncated = out.truncated || files.len() > GIT_MAX_FILES;
    let files = files.into_iter().take(GIT_MAX_FILES).collect();
    Ok(GitCommitFiles { files, truncated })
}

fn parse_name_status(data: &[u8]) -> Vec<GitFileChange> {
    let mut out = Vec::new();
    for line in String::from_utf8_lossy(data).lines() {
        if line.trim().is_empty() {
            continue;
        }
        let mut parts = line.split('\t');
        let status = parts.next().unwrap_or("").trim().to_string();
        if status.is_empty() {
            continue;
        }
        let first = parts.next().unwrap_or("").to_string();
        if status.starts_with('R') || status.starts_with('C') {
            out.push(GitFileChange {
                status,
                path: parts.next().unwrap_or("").to_string(),
                old_path: Some(first),
            });
        } else {
            out.push(GitFileChange { status, path: first, old_path: None });
        }
    }
    out
}

pub async fn git_refs_exec<H>(
    handle: &russh::client::Handle<H>,
    root: &str,
) -> Result<Vec<GitRef>, String>
where
    H: russh::client::Handler + Send + Sync,
{
    let args = "for-each-ref --format='%(refname:short)\t%(refname)\t%(objecttype)\t%(objectname)\t%(*objectname)' refs/heads refs/remotes refs/tags";
    let out = git_exec(handle, root, args).await?;
    if out.code != 0 {
        let detail = if out.stderr.trim().is_empty() {
            format!("退出码 {}", out.code)
        } else {
            out.stderr.trim().to_string()
        };
        return Err(format!("读取分支/标签失败：{detail}"));
    }
    Ok(parse_refs(&out.stdout))
}

fn parse_refs(data: &[u8]) -> Vec<GitRef> {
    let mut out = Vec::new();
    for line in String::from_utf8_lossy(data).lines() {
        if line.trim().is_empty() {
            continue;
        }
        let mut f = line.splitn(5, '\t');
        let name = f.next().unwrap_or("").trim().to_string();
        let full = f.next().unwrap_or("").trim();
        let _objecttype = f.next().unwrap_or("").trim();
        let object = f.next().unwrap_or("").trim().to_string();
        // annotated tag 的 objectname 是 tag 对象，*objectname 才是它指向的提交
        let peeled = f.next().unwrap_or("").trim().to_string();
        let kind = if full.starts_with("refs/heads/") {
            "branch"
        } else if full.starts_with("refs/remotes/") {
            "remote"
        } else if full.starts_with("refs/tags/") {
            "tag"
        } else {
            continue;
        };
        // origin/HEAD 之类的符号引用没有跳转价值
        if name.ends_with("/HEAD") {
            continue;
        }
        let hash = if peeled.is_empty() { object } else { peeled };
        if name.is_empty() || hash.is_empty() {
            continue;
        }
        out.push(GitRef { name, kind: kind.to_string(), hash });
    }
    let order = |k: &str| match k {
        "branch" => 0,
        "tag" => 1,
        _ => 2,
    };
    out.sort_by(|a, b| order(&a.kind).cmp(&order(&b.kind)).then_with(|| a.name.cmp(&b.name)));
    out
}

pub async fn git_diff_exec<H>(
    handle: &russh::client::Handle<H>,
    root: &str,
    from: &str,
    to: Option<&str>,
    path: Option<&str>,
) -> Result<GitDiff, String>
where
    H: russh::client::Handler + Send + Sync,
{
    check_rev(from)?;
    let mut args = format!("diff --no-color --no-ext-diff -M -U{GIT_DIFF_CONTEXT} {}", shell_quote(from));
    if let Some(t) = to {
        check_rev(t)?;
        args.push_str(&format!(" {}", shell_quote(t)));
    }
    if let Some(p) = path {
        let rel = git_rel(root, p)?;
        args.push_str(&format!(" -- {}", shell_quote(&rel)));
    }
    let out = git_exec(handle, root, &args).await?;
    if out.code != 0 {
        let detail = if out.stderr.trim().is_empty() {
            format!("退出码 {}", out.code)
        } else {
            out.stderr.trim().to_string()
        };
        return Err(format!("生成差异失败：{detail}"));
    }
    let (text, cut) = truncate_text(String::from_utf8_lossy(&out.stdout).into_owned(), GIT_DIFF_MAX_BYTES);
    Ok(GitDiff { text, truncated: out.truncated || cut })
}

pub async fn git_commit_diff_exec<H>(
    handle: &russh::client::Handle<H>,
    root: &str,
    rev: &str,
    path: &str,
) -> Result<GitDiff, String>
where
    H: russh::client::Handler + Send + Sync,
{
    check_rev(rev)?;
    let rel = git_rel(root, path)?;
    // 与改动文件列表保持一致：合并提交按第一父提交比较，根提交直接展示新增
    let args = format!(
        "show --no-color --format= -p -M --first-parent -U{GIT_DIFF_CONTEXT} {} -- {}",
        shell_quote(rev),
        shell_quote(&rel)
    );
    let out = git_exec(handle, root, &args).await?;
    if out.code != 0 {
        let detail = if out.stderr.trim().is_empty() {
            format!("退出码 {}", out.code)
        } else {
            out.stderr.trim().to_string()
        };
        return Err(format!("生成提交差异失败：{detail}"));
    }
    let (text, cut) = truncate_text(String::from_utf8_lossy(&out.stdout).into_owned(), GIT_DIFF_MAX_BYTES);
    Ok(GitDiff { text, truncated: out.truncated || cut })
}

/// 远端站内复制：走远端 cp -R，避免把大目录先下载再上传
pub async fn copy_path_exec<H>(
    handle: &russh::client::Handle<H>,
    from: &str,
    to: &str,
) -> Result<(), String>
where
    H: russh::client::Handler + Send + Sync,
{
    let cancel = AtomicBool::new(false);
    let cmd = format!("cp -R -p {} {}", shell_quote(from), shell_quote(to));
    let out = exec_capture(handle, &cmd, &cancel).await?;
    if out.code != 0 {
        let detail = if out.stderr.trim().is_empty() {
            format!("退出码 {}", out.code)
        } else {
            out.stderr.trim().to_string()
        };
        return Err(format!("复制失败：{detail}"));
    }
    Ok(())
}

// ---------- Tauri 命令 ----------

fn job_tx(registry: &State<Mutex<SftpRegistry>>, sid: &str) -> Result<mpsc::UnboundedSender<SftpJob>, String> {
    let guard = registry.lock().unwrap();
    guard.entries.get(sid).cloned().ok_or("该会话未打开 SFTP".to_string())
}

#[tauri::command]
pub fn local_remove(path: String, recursive: bool) -> Result<(), String> {
    let p = PathBuf::from(&path);
    if p.is_dir() {
        if recursive {
            std::fs::remove_dir_all(&p).map_err(|e| e.to_string())?;
        } else {
            std::fs::remove_dir(&p).map_err(|e| e.to_string())?;
        }
    } else {
        std::fs::remove_file(&p).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub fn local_rename(from: String, to: String) -> Result<(), String> {
    std::fs::rename(&from, &to).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn local_mkdir(path: String) -> Result<(), String> {
    std::fs::create_dir(&path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            format!("{path} 已存在")
        } else {
            e.to_string()
        }
    })
}

fn copy_local_tree(src: &Path, dst: &Path) -> Result<(), String> {
    let lmd = std::fs::symlink_metadata(src).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    if lmd.file_type().is_symlink() {
        let target = std::fs::read_link(src).map_err(|e| e.to_string())?;
        std::os::unix::fs::symlink(target, dst).map_err(|e| e.to_string())?;
        return Ok(());
    }
    #[cfg(unix)]
    let md = lmd;
    #[cfg(not(unix))]
    let md = std::fs::metadata(src).map_err(|e| e.to_string())?;
    if md.is_dir() {
        std::fs::create_dir_all(dst).map_err(|e| e.to_string())?;
        for entry in std::fs::read_dir(src).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            copy_local_tree(&entry.path(), &dst.join(entry.file_name()))?;
        }
        let _ = std::fs::set_permissions(dst, md.permissions());
    } else {
        if let Some(parent) = dst.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::copy(src, dst).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub fn local_copy_path(from: String, to: String) -> Result<(), String> {
    let src = PathBuf::from(&from);
    let dst = PathBuf::from(&to);
    if !src.exists() {
        return Err(format!("源路径不存在: {from}"));
    }
    copy_local_tree(&src, &dst).map_err(|e| format!("复制失败：{e}"))
}

/// 在独立 SSH 连接上建立 SFTP：与终端会话共用 sid，互不干扰。
#[tauri::command]
pub async fn sftp_open(
    app: AppHandle,
    registry: State<'_, Mutex<SftpRegistry>>,
    store: State<'_, Mutex<crate::store::ServerStore>>,
    secrets: State<'_, Mutex<crate::secrets::SecretStore>>,
    sid: String,
    profile_id: String,
    password: Option<String>,
    proxy_passwords: Option<std::collections::HashMap<String, String>>,
) -> Result<(), String> {
    {
        let guard = registry.lock().unwrap();
        if guard.entries.contains_key(&sid) {
            return Ok(()); // 已打开
        }
    }
    let profile = store
        .lock()
        .unwrap()
        .servers
        .iter()
        .find(|s| s.id == profile_id)
        .cloned()
        .ok_or_else(|| format!("未找到服务器 {profile_id}"))?;

    let mut passwords = {
        let st = store.lock().unwrap();
        let sec = secrets.lock().unwrap();
        sec.resolve_all(&st)
    };
    if let Some(pp) = proxy_passwords {
        passwords.extend(pp);
    }
    if let Some(pw) = password {
        passwords.insert(profile_id.clone(), pw);
    }
    let (mut handle, guards) = crate::jump::connect_chain(app.clone(), &*store, &profile, &passwords).await?;

    let channel = handle
        .channel_open_session()
        .await
        .map_err(|e| e.to_string())?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|e| format!("SFTP 子系统不可用: {e}"))?;

    let session = SftpSession::new(channel.into_stream())
        .await
        .map_err(|e| format!("SFTP 初始化失败: {e}"))?;

    let worker_tx = spawn_worker(app, sid.clone(), session, handle, guards);
    registry.lock().unwrap().entries.insert(sid, worker_tx);
    Ok(())
}

/// 打开/聚焦独立的 SFTP 窗口。密码不注入窗口，前端只在 sftp_open 成功后才调用。
///
/// 必须是 async 命令：Windows 上在同步命令/事件回调里调用 `WebviewWindowBuilder::build()`
/// 会死锁（wry #583），表现为窗口弹出但空白、关不掉、整个应用卡死只能强杀。
#[tauri::command]
pub async fn open_sftp_window(
    app: AppHandle,
    sid: String,
    profile_id: String,
    title: String,
) -> Result<(), String> {
    let label = format!("sftp-{sid}");
    if let Some(win) = app.get_webview_window(&label) {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        return Ok(());
    }
    let script = format!(
        "window.__LTERM_SFTP__ = {};",
        serde_json::json!({"sid": sid, "profileId": profile_id})
    );
    tauri::WebviewWindowBuilder::new(&app, &label, tauri::WebviewUrl::App("sftp".into()))
        .title(title)
        .inner_size(1000.0, 720.0)
        .min_inner_size(640.0, 420.0)
        .initialization_script(script)
        .build()
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// 打开/聚焦独立的远程文件浏览器窗口。与 SFTP 窗口（`sftp-{sid}`）互不共用。
///
/// 与 `open_sftp_window` 一样必须是 async，否则 Windows 上会死锁（wry #583）。
#[tauri::command]
pub async fn open_files_window(
    app: AppHandle,
    sid: String,
    profile_id: String,
    title: String,
) -> Result<(), String> {
    let label = format!("files-{sid}");
    if let Some(win) = app.get_webview_window(&label) {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        return Ok(());
    }
    let script = format!(
        "window.__LTERM_FILES__ = {};",
        serde_json::json!({"sid": sid, "profileId": profile_id})
    );
    let win = tauri::WebviewWindowBuilder::new(&app, &label, tauri::WebviewUrl::App("files".into()))
        .title(title)
        .inner_size(1100.0, 760.0)
        .min_inner_size(720.0, 480.0)
        .initialization_script(script)
        .build()
        .map_err(|e| e.to_string())?;

    // WebKitWebProcess 崩溃后窗口只剩白屏：记下原因并自动重载，至少恢复成可用的文件浏览器
    #[cfg(target_os = "linux")]
    {
        use webkit2gtk::WebViewExt;
        let app2 = app.clone();
        let win2 = win.clone();
        let _ = win.with_webview(move |webview| {
            let view = webview.inner();
            view.connect_web_process_terminated(move |_, reason| {
                let secs = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let msg = format!("[{secs}] files webview process terminated: {reason:?}\n");
                eprintln!("{msg}");
                let dir = crate::resolve_data_dir(Some(&app2));
                let _ = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(dir.join("webview-crash.log"))
                    .and_then(|mut f| {
                        use std::io::Write;
                        f.write_all(msg.as_bytes())
                    });
                let w = win2.clone();
                let _ = glib::timeout_add_local_once(std::time::Duration::from_millis(200), move || {
                    let _ = w.reload();
                });
            });
        });
    }

    Ok(())
}

/// 打开/聚焦独立的 Git 记录/日志窗口。窗口已打开时只聚焦并推送新的打开参数。
#[tauri::command]
pub async fn open_git_window(
    app: AppHandle,
    sid: String,
    root: String,
    branch: String,
    file_path: Option<String>,
    title: String,
) -> Result<(), String> {
    let label = format!("git-{sid}");
    let payload = serde_json::json!({
        "sid": sid,
        "root": root,
        "branch": branch,
        "filePath": file_path,
    });
    if let Some(win) = app.get_webview_window(&label) {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        let _ = app.emit_to(label.as_str(), "git-open", payload);
        return Ok(());
    }
    let script = format!("window.__LTERM_GIT__ = {payload};");
    tauri::WebviewWindowBuilder::new(&app, &label, tauri::WebviewUrl::App("git".into()))
        .title(title)
        .inner_size(1200.0, 800.0)
        .min_inner_size(720.0, 480.0)
        .initialization_script(script)
        .build()
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// 从独立 Git 窗口请求远程文件浏览器打开/定位工作区文件。
#[tauri::command]
pub fn files_open_path(app: AppHandle, sid: String, path: String) -> Result<(), String> {
    let label = format!("files-{sid}");
    let win = app.get_webview_window(&label).ok_or_else(|| "远程文件浏览窗口未打开".to_string())?;
    let _ = win.unminimize();
    let _ = win.show();
    let _ = win.set_focus();
    app.emit_to(label.as_str(), "files-open-path", serde_json::json!({ "path": path }))
        .map_err(|e| e.to_string())
}

#[derive(Clone, Serialize)]
pub struct LocalEntry {
    pub name: String,
    pub path: String,
    pub size: u64,
    pub is_dir: bool,
    /// 自身是软链接（is_dir 反映的是链接指向的目标）
    pub is_link: bool,
    pub modified: u64,
    pub mode: Option<u32>,
    pub user: Option<String>,
    pub group: Option<String>,
}

#[tauri::command]
pub fn local_list(path: String) -> Result<Vec<LocalEntry>, String> {
    let dir = PathBuf::from(&path);
    let rd = std::fs::read_dir(&dir).map_err(|e| format!("读取本地目录失败: {e}"))?;
    let mut out = Vec::new();
    for e in rd.flatten() {
        // DirEntry::metadata 在 Unix 上是 lstat 语义：软链接会被算成普通文件，
        // 于是指向目录的链接既排在文件里、双击还走上传。目录判定与权限都用跟随链接的
        // Path::metadata，链接本身的存在性用 file_type（它不跟随）来标。
        let is_link = e.file_type().map(|t| t.is_symlink()).unwrap_or(false);
        let md = e.path().metadata().ok();
        out.push(LocalEntry {
            name: e.file_name().to_string_lossy().into_owned(),
            path: e.path().to_string_lossy().into_owned(),
            size: md.as_ref().map(|m| m.len()).unwrap_or(0),
            is_dir: md.as_ref().map(|m| m.is_dir()).unwrap_or(false),
            is_link,
            modified: md.as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0),
            mode: md.as_ref().and_then(unix_perm::mode_of),
            user: md.as_ref().and_then(unix_perm::owner_of),
            group: md.as_ref().and_then(unix_perm::group_of),
        });
    }
    out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(out)
}

#[tauri::command]
pub fn local_home() -> String {
    dirs_home().unwrap_or_else(|| "/".to_string())
}

fn dirs_home() -> Option<String> {
    std::env::var("HOME").ok().or_else(|| std::env::var("USERPROFILE").ok())
}

#[tauri::command]
pub async fn sftp_list(
    registry: State<'_, Mutex<SftpRegistry>>,
    sid: String,
    path: String,
) -> Result<Vec<SftpEntry>, String> {
    let tx = job_tx(&registry, &sid)?;
    let (reply_tx, reply_rx) = oneshot::channel();
    tx.send(SftpJob::List { path, reply: reply_tx }).map_err(|_| "SFTP worker 已退出".to_string())?;
    reply_rx.await.map_err(|_| "SFTP 响应丢失".to_string())?
}

#[tauri::command]
pub async fn sftp_canonicalize(
    registry: State<'_, Mutex<SftpRegistry>>,
    sid: String,
    path: String,
) -> Result<String, String> {
    let tx = job_tx(&registry, &sid)?;
    let (r, rx) = oneshot::channel();
    tx.send(SftpJob::Canonicalize { path, reply: r }).map_err(|_| "worker 已退出".to_string())?;
    rx.await.map_err(|_| "响应丢失".to_string())?
}

#[tauri::command]
pub async fn sftp_preview(
    registry: State<'_, Mutex<SftpRegistry>>,
    sid: String,
    path: String,
) -> Result<PreviewPayload, String> {
    let tx = job_tx(&registry, &sid)?;
    let (r, rx) = oneshot::channel();
    tx.send(SftpJob::Preview { path, reply: r }).map_err(|_| "SFTP worker 已退出".to_string())?;
    rx.await.map_err(|_| "SFTP 响应丢失".to_string())?
}

#[tauri::command]
pub async fn sftp_preview_save(
    registry: State<'_, Mutex<SftpRegistry>>,
    sid: String,
    path: String,
    text: String,
    encoding: String,
    bom: bool,
    expect_mtime: u64,
    expect_size: u64,
    force: bool,
) -> Result<SaveOutcome, String> {
    let bytes = encode_text(&text, &encoding, bom)?;
    let tx = job_tx(&registry, &sid)?;
    let (r, rx) = oneshot::channel();
    tx.send(SftpJob::SaveText { path, data: bytes, expect_mtime, expect_size, force, reply: r })
        .map_err(|_| "SFTP worker 已退出".to_string())?;
    rx.await.map_err(|_| "SFTP 响应丢失".to_string())?
}

#[tauri::command]
pub async fn sftp_stat(
    registry: State<'_, Mutex<SftpRegistry>>,
    sid: String,
    path: String,
) -> Result<PathInfo, String> {
    let tx = job_tx(&registry, &sid)?;
    let (r, rx) = oneshot::channel();
    tx.send(SftpJob::Stat { path, reply: r }).map_err(|_| "SFTP worker 已退出".to_string())?;
    rx.await.map_err(|_| "SFTP 响应丢失".to_string())?
}

#[tauri::command]
pub async fn sftp_search_files(
    registry: State<'_, Mutex<SftpRegistry>>,
    sid: String,
    search_id: String,
    root: String,
    query: String,
    case_sensitive: bool,
    whole_match: bool,
    recursive: bool,
) -> Result<SearchOutcome, String> {
    let cancel = Arc::new(AtomicBool::new(false));
    let tx = {
        let mut guard = registry.lock().unwrap();
        let tx = guard.entries.get(&sid).cloned().ok_or_else(|| "该会话未打开 SFTP".to_string())?;
        guard.searches.insert(search_id.clone(), cancel.clone());
        tx
    };
    let (r, rx) = oneshot::channel();
    if tx.send(SftpJob::SearchFiles {
        root,
        query,
        case_sensitive,
        whole_match,
        recursive,
        cancel,
        reply: r,
    }).is_err() {
        registry.lock().unwrap().searches.remove(&search_id);
        return Err("SFTP worker 已退出".to_string());
    }
    let res = rx.await.map_err(|_| "SFTP 响应丢失".to_string())?;
    registry.lock().unwrap().searches.remove(&search_id);
    res
}

#[tauri::command]
pub async fn sftp_search_text(
    registry: State<'_, Mutex<SftpRegistry>>,
    sid: String,
    search_id: String,
    root: String,
    query: String,
    filter: String,
    include_binary: bool,
    case_sensitive: bool,
    whole_match: bool,
    encoding: String,
    recursive: bool,
) -> Result<SearchOutcome, String> {
    let cancel = Arc::new(AtomicBool::new(false));
    let tx = {
        let mut guard = registry.lock().unwrap();
        let tx = guard.entries.get(&sid).cloned().ok_or_else(|| "该会话未打开 SFTP".to_string())?;
        guard.searches.insert(search_id.clone(), cancel.clone());
        tx
    };
    let (r, rx) = oneshot::channel();
    if tx.send(SftpJob::SearchText {
        root,
        query,
        filter,
        include_binary,
        case_sensitive,
        whole_match,
        encoding,
        recursive,
        cancel,
        reply: r,
    }).is_err() {
        registry.lock().unwrap().searches.remove(&search_id);
        return Err("SFTP worker 已退出".to_string());
    }
    let res = rx.await.map_err(|_| "SFTP 响应丢失".to_string())?;
    registry.lock().unwrap().searches.remove(&search_id);
    res
}

#[tauri::command]
pub fn sftp_search_cancel(registry: State<'_, Mutex<SftpRegistry>>, search_id: String) {
    if let Some(flag) = registry.lock().unwrap().searches.get(&search_id) {
        flag.store(true, Ordering::Relaxed);
    }
}

#[tauri::command]
pub async fn sftp_git_info(
    registry: State<'_, Mutex<SftpRegistry>>,
    sid: String,
    dir: String,
) -> Result<GitRepoInfo, String> {
    let tx = job_tx(&registry, &sid)?;
    let (r, rx) = oneshot::channel();
    tx.send(SftpJob::GitInfo { dir, reply: r }).map_err(|_| "SFTP worker 已退出".to_string())?;
    rx.await.map_err(|_| "SFTP 响应丢失".to_string())?
}

#[tauri::command]
pub async fn sftp_git_log(
    registry: State<'_, Mutex<SftpRegistry>>,
    sid: String,
    root: String,
    path: Option<String>,
    follow: bool,
    limit: u32,
    skip: u32,
) -> Result<Vec<GitCommit>, String> {
    let tx = job_tx(&registry, &sid)?;
    let (r, rx) = oneshot::channel();
    tx.send(SftpJob::GitLog { root, path, follow, limit, skip, reply: r })
        .map_err(|_| "SFTP worker 已退出".to_string())?;
    rx.await.map_err(|_| "SFTP 响应丢失".to_string())?
}

#[tauri::command]
pub async fn sftp_git_files(
    registry: State<'_, Mutex<SftpRegistry>>,
    sid: String,
    root: String,
    rev: String,
) -> Result<GitCommitFiles, String> {
    let tx = job_tx(&registry, &sid)?;
    let (r, rx) = oneshot::channel();
    tx.send(SftpJob::GitFiles { root, rev, reply: r }).map_err(|_| "SFTP worker 已退出".to_string())?;
    rx.await.map_err(|_| "SFTP 响应丢失".to_string())?
}

#[tauri::command]
pub async fn sftp_copy_path(
    registry: State<'_, Mutex<SftpRegistry>>,
    sid: String,
    from: String,
    to: String,
) -> Result<(), String> {
    let tx = job_tx(&registry, &sid)?;
    let (r, rx) = oneshot::channel();
    tx.send(SftpJob::CopyPath { from, to, reply: r }).map_err(|_| "SFTP worker 已退出".to_string())?;
    rx.await.map_err(|_| "SFTP 响应丢失".to_string())?
}

#[tauri::command]
pub async fn sftp_git_refs(
    registry: State<'_, Mutex<SftpRegistry>>,
    sid: String,
    root: String,
) -> Result<Vec<GitRef>, String> {
    let tx = job_tx(&registry, &sid)?;
    let (r, rx) = oneshot::channel();
    tx.send(SftpJob::GitRefs { root, reply: r }).map_err(|_| "SFTP worker 已退出".to_string())?;
    rx.await.map_err(|_| "SFTP 响应丢失".to_string())?
}

#[tauri::command]
pub async fn sftp_git_diff(
    registry: State<'_, Mutex<SftpRegistry>>,
    sid: String,
    root: String,
    from: String,
    to: Option<String>,
    path: Option<String>,
) -> Result<GitDiff, String> {
    let tx = job_tx(&registry, &sid)?;
    let (r, rx) = oneshot::channel();
    tx.send(SftpJob::GitDiff { root, from, to, path, reply: r })
        .map_err(|_| "SFTP worker 已退出".to_string())?;
    rx.await.map_err(|_| "SFTP 响应丢失".to_string())?
}

#[tauri::command]
pub async fn sftp_git_commit_diff(
    registry: State<'_, Mutex<SftpRegistry>>,
    sid: String,
    root: String,
    rev: String,
    path: String,
) -> Result<GitDiff, String> {
    let tx = job_tx(&registry, &sid)?;
    let (r, rx) = oneshot::channel();
    tx.send(SftpJob::GitCommitDiff { root, rev, path, reply: r })
        .map_err(|_| "SFTP worker 已退出".to_string())?;
    rx.await.map_err(|_| "SFTP 响应丢失".to_string())?
}

#[tauri::command]
pub async fn sftp_mkdir(registry: State<'_, Mutex<SftpRegistry>>, sid: String, path: String) -> Result<(), String> {
    let tx = job_tx(&registry, &sid)?;
    let (r, rx) = oneshot::channel();
    tx.send(SftpJob::Mkdir { path, reply: r }).map_err(|_| "worker 已退出".to_string())?;
    rx.await.map_err(|_| "响应丢失".to_string())?
}

#[tauri::command]
pub async fn sftp_remove(registry: State<'_, Mutex<SftpRegistry>>, sid: String, path: String, recursive: bool) -> Result<(), String> {
    let tx = job_tx(&registry, &sid)?;
    let (r, rx) = oneshot::channel();
    tx.send(SftpJob::Remove { path, recursive, reply: r }).map_err(|_| "worker 已退出".to_string())?;
    rx.await.map_err(|_| "响应丢失".to_string())?
}

#[tauri::command]
pub async fn sftp_rename(registry: State<'_, Mutex<SftpRegistry>>, sid: String, from: String, to: String) -> Result<(), String> {
    let tx = job_tx(&registry, &sid)?;
    let (r, rx) = oneshot::channel();
    tx.send(SftpJob::Rename { from, to, reply: r }).map_err(|_| "worker 已退出".to_string())?;
    rx.await.map_err(|_| "响应丢失".to_string())?
}

#[derive(Deserialize)]
pub struct TransferReq {
    pub sid: String,
    pub transfer_id: String,
    pub from: String,
    pub to: String,
}

/// from→to 均为绝对路径；方向由 worker 内 local/remote 语义决定（download:true 表示远端→本地）
#[tauri::command]
pub fn sftp_transfer(registry: State<'_, Mutex<SftpRegistry>>, req: TransferReq, download: bool) -> Result<(), String> {
    let tx = job_tx(&registry, &req.sid)?;
    let job = if download {
        SftpJob::Download { remote: req.from, local: req.to, transfer_id: req.transfer_id }
    } else {
        SftpJob::Upload { local: req.from, remote: req.to, transfer_id: req.transfer_id }
    };
    tx.send(job).map_err(|_| "worker 已退出".to_string())
}

#[tauri::command]
pub fn sftp_cancel(registry: State<'_, Mutex<SftpRegistry>>, sid: String, transfer_id: String) -> Result<(), String> {
    let tx = job_tx(&registry, &sid)?;
    tx.send(SftpJob::Cancel { transfer_id }).map_err(|_| "worker 已退出".to_string())
}

// ---------- 远端文件编辑 ----------

fn compute_sha256(path: &str) -> Result<String, String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn mtime_secs(md: &std::fs::Metadata) -> u64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn local_sig(path: &str) -> (u64, u64) {
    match std::fs::metadata(path) {
        Ok(md) => (md.len(), mtime_secs(&md)),
        Err(_) => (0, 0),
    }
}

struct LocalSnapshot {
    exists: bool,
    size: u64,
    mtime: u64,
    hash: String,
}

fn snapshot_local(path: &str) -> LocalSnapshot {
    match std::fs::metadata(path) {
        Ok(md) => LocalSnapshot {
            exists: true,
            size: md.len(),
            mtime: mtime_secs(&md),
            hash: compute_sha256(path).unwrap_or_default(),
        },
        Err(_) => LocalSnapshot {
            exists: false,
            size: 0,
            mtime: 0,
            hash: String::new(),
        },
    }
}

fn is_binary(path: &str) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 8192];
    let n = f.read(&mut buf).unwrap_or(0);
    buf[..n].contains(&0u8)
}

fn remote_basename(remote: &str) -> Result<String, String> {
    let base = remote
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("file");
    if base.contains('\\') || base.contains("..") {
        return Err("非法文件名".to_string());
    }
    Ok(base.to_string())
}

fn new_edit_paths(remote: &str) -> Result<(String, String), String> {
    let base = remote_basename(remote)?;
    let root = std::env::temp_dir().join("lterm-edit");
    std::fs::create_dir_all(&root).map_err(|e| format!("创建临时目录失败: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700));
    }
    let dir = root.join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建临时目录失败: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let local = dir.join(&base);
    Ok((
        dir.to_string_lossy().into_owned(),
        local.to_string_lossy().into_owned(),
    ))
}

async fn edit_download(
    sftp: &SftpSession,
    remote: &str,
    local: &str,
) -> Result<(u64, u64, Option<u32>), String> {
    let meta = sftp
        .metadata(remote)
        .await
        .map_err(|e| format!("远端 stat 失败: {e}"))?;
    if meta.is_dir() {
        return Err("目录不能编辑".to_string());
    }
    let size = meta.size.unwrap_or(0);
    if size > MAX_EDIT_BYTES {
        return Err("文件过大（上限 4 MiB），请下载后编辑".to_string());
    }
    let mut noop = |_: u64, _: u64| {};
    download_core(sftp, remote, local, None, &mut noop).await?;
    Ok((
        meta.mtime.unwrap_or(0) as u64,
        size,
        meta.permissions.map(|p| p & 0o7777),
    ))
}

async fn edit_upload(
    sftp: &SftpSession,
    remote: &str,
    local: &str,
    force: bool,
    expect_mtime: u64,
    expect_size: u64,
) -> Result<EditUploadOutcome, String> {
    let meta = sftp
        .metadata(remote)
        .await
        .map_err(|e| format!("远端 stat 失败: {e}"))?;
    let mtime = meta.mtime.unwrap_or(0) as u64;
    let size = meta.size.unwrap_or(0);
    let mode = meta.permissions.map(|p| p & 0o7777);
    if !force && (mtime != expect_mtime || size != expect_size) {
        return Ok(EditUploadOutcome {
            conflict: true,
            size,
            mtime,
            mode,
        });
    }
    let mut noop = |_: u64, _: u64| {};
    upload_core(sftp, local, remote, None, &mut noop).await?;
    let meta = sftp
        .metadata(remote)
        .await
        .map_err(|e| format!("远端 stat 失败: {e}"))?;
    Ok(EditUploadOutcome {
        conflict: false,
        size: meta.size.unwrap_or(size),
        mtime: meta.mtime.unwrap_or(0) as u64,
        mode: meta.permissions.map(|p| p & 0o7777).or(mode),
    })
}

fn update_session(
    app: &AppHandle,
    edit_id: &str,
    f: impl FnOnce(&mut EditSession),
) -> Option<EditInfo> {
    let state = app.state::<Mutex<EditRegistry>>();
    let mut guard = state.lock().unwrap();
    let s = guard.sessions.get_mut(edit_id)?;
    f(s);
    Some(s.info(edit_id))
}

fn update_and_emit(app: &AppHandle, edit_id: &str, f: impl FnOnce(&mut EditSession)) {
    if let Some(info) = update_session(app, edit_id, f) {
        let _ = app.emit(EDIT_STATUS_EVENT, info);
    }
}

fn session_snapshot(app: &AppHandle, edit_id: &str) -> Option<(u64, u64, String, String)> {
    let state = app.state::<Mutex<EditRegistry>>();
    let guard = state.lock().unwrap();
    guard.sessions.get(edit_id).map(|s| {
        (
            s.remote_mtime,
            s.remote_size,
            s.status.clone(),
            s.last_hash.clone(),
        )
    })
}

/// 命令与 watcher 共用的上传逻辑：冲突/成功/失败都会更新会话并广播状态。
async fn sync_upload(
    app: &AppHandle,
    tx: &mpsc::UnboundedSender<SftpJob>,
    edit_id: &str,
    force: bool,
) -> Result<EditUploadOutcome, String> {
    let (remote, local, expect_mtime, expect_size) = {
        let state = app.state::<Mutex<EditRegistry>>();
        let guard = state.lock().unwrap();
        let s = guard
            .sessions
            .get(edit_id)
            .ok_or_else(|| "编辑会话不存在".to_string())?;
        (s.remote.clone(), s.local.clone(), s.remote_mtime, s.remote_size)
    };
    let (reply_tx, reply_rx) = oneshot::channel();
    let job = SftpJob::EditUpload {
        remote,
        local: local.clone(),
        force,
        expect_mtime,
        expect_size,
        reply: reply_tx,
    };
    if tx.send(job).is_err() {
        update_and_emit(app, edit_id, |s| {
            s.status = "error".into();
            s.message = DISCONNECTED_MSG.into();
        });
        return Err(DISCONNECTED_MSG.to_string());
    }
    let res = match reply_rx.await {
        Ok(v) => v,
        Err(_) => {
            update_and_emit(app, edit_id, |s| {
                s.status = "error".into();
                s.message = "SFTP 响应丢失".into();
            });
            return Err("SFTP 响应丢失".to_string());
        }
    };
    let res = res.map_err(|e| {
        // 注意：这里不能更新 last_hash。last_hash 只代表"已成功同步到远端的内容"，
        // 失败时保留旧值，否则「结束编辑（同步后结束）」会误判为无改动而丢掉本地修改。
        update_and_emit(app, edit_id, |s| {
            s.status = "error".into();
            s.message = e.clone();
        });
        e
    })?;
    if res.conflict {
        update_and_emit(app, edit_id, |s| {
            s.status = "conflict".into();
            s.message = "远端文件已被修改".into();
        });
        return Ok(res);
    }
    let hash = compute_sha256(&local).unwrap_or_default();
    update_and_emit(app, edit_id, |s| {
        s.last_hash = hash;
        s.remote_mtime = res.mtime;
        s.remote_size = res.size;
        s.status = "synced".into();
        s.message = String::new();
    });
    Ok(res)
}

struct EditWatch {
    app: AppHandle,
    edit_id: String,
    tx: mpsc::UnboundedSender<SftpJob>,
    local: String,
    baseline_sig: (u64, u64),
    baseline_hash: String,
}

fn spawn_watcher(w: EditWatch, mut cancel_rx: oneshot::Receiver<()>) {
    tauri::async_runtime::spawn(async move {
        let mut last_sig = w.baseline_sig;
        let mut last_hash = w.baseline_hash;
        let mut stable: u32 = 0;
        loop {
            tokio::select! {
                _ = &mut cancel_rx => break,
                _ = tokio::time::sleep(std::time::Duration::from_millis(800)) => {}
            }
            let path = w.local.clone();
            let snap = match tokio::task::spawn_blocking(move || snapshot_local(&path)).await {
                Ok(s) => s,
                Err(_) => continue,
            };
            if !snap.exists {
                update_and_emit(&w.app, &w.edit_id, |s| {
                    s.status = "missing".into();
                    s.message = "本地文件已丢失".into();
                });
                break;
            }
            let sig = (snap.size, snap.mtime);
            if sig == last_sig {
                stable += 1;
            } else {
                last_sig = sig;
                stable = 0;
                continue;
            }
            if stable < 1 {
                continue;
            }
            if snap.hash == last_hash {
                continue;
            }
            let Some((_, _, status, sess_hash)) = session_snapshot(&w.app, &w.edit_id) else {
                break;
            };
            if status == "conflict" {
                continue;
            }
            if snap.hash == sess_hash {
                last_hash = snap.hash;
                continue;
            }
            update_and_emit(&w.app, &w.edit_id, |s| {
                s.status = "syncing".into();
                s.message = String::new();
            });
            match sync_upload(&w.app, &w.tx, &w.edit_id, false).await {
                Ok(out) => {
                    if !out.conflict {
                        last_hash = snap.hash;
                    }
                }
                Err(e) => {
                    if e == DISCONNECTED_MSG {
                        break;
                    }
                    last_hash = snap.hash;
                }
            }
        }
    });
}

#[tauri::command]
pub async fn sftp_edit_begin(
    app: AppHandle,
    registry: State<'_, Mutex<SftpRegistry>>,
    edits: State<'_, Mutex<EditRegistry>>,
    sid: String,
    remote: String,
) -> Result<EditInfo, String> {
    let tx = job_tx(&registry, &sid)?;
    let (dir, local) = new_edit_paths(&remote)?;
    let (reply_tx, reply_rx) = oneshot::channel();
    let job = SftpJob::EditDownload {
        remote: remote.clone(),
        local: local.clone(),
        reply: reply_tx,
    };
    if tx.send(job).is_err() {
        let _ = std::fs::remove_dir_all(&dir);
        return Err("SFTP worker 已退出".to_string());
    }
    let (mtime, size, _mode) = match reply_rx.await {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e);
        }
        Err(_) => {
            let _ = std::fs::remove_dir_all(&dir);
            return Err("SFTP 响应丢失".to_string());
        }
    };
    if is_binary(&local) {
        let _ = std::fs::remove_dir_all(&dir);
        return Err("疑似二进制文件，无法文本编辑".to_string());
    }
    let baseline = compute_sha256(&local).map_err(|e| {
        let _ = std::fs::remove_dir_all(&dir);
        e
    })?;
    let init_sig = local_sig(&local);
    let edit_id = uuid::Uuid::new_v4().to_string();
    let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
    let info = {
        let mut guard = edits.lock().unwrap();
        let session = EditSession {
            sid: sid.clone(),
            remote: remote.clone(),
            local: local.clone(),
            dir: dir.clone(),
            remote_mtime: mtime,
            remote_size: size,
            last_hash: baseline.clone(),
            status: "synced".to_string(),
            message: String::new(),
            cancel: Some(cancel_tx),
        };
        let info = session.info(&edit_id);
        guard.sessions.insert(edit_id.clone(), session);
        info
    };
    spawn_watcher(
        EditWatch {
            app: app.clone(),
            edit_id,
            tx,
            local,
            baseline_sig: init_sig,
            baseline_hash: baseline,
        },
        cancel_rx,
    );
    let _ = app.emit(EDIT_STATUS_EVENT, info.clone());
    Ok(info)
}

#[tauri::command]
pub async fn sftp_edit_upload(
    app: AppHandle,
    registry: State<'_, Mutex<SftpRegistry>>,
    edits: State<'_, Mutex<EditRegistry>>,
    sid: String,
    edit_id: String,
    force: bool,
) -> Result<EditUploadOutcome, String> {
    let _ = &edits;
    let tx = job_tx(&registry, &sid)?;
    sync_upload(&app, &tx, &edit_id, force).await
}

#[tauri::command]
pub async fn sftp_edit_end(
    app: AppHandle,
    registry: State<'_, Mutex<SftpRegistry>>,
    edits: State<'_, Mutex<EditRegistry>>,
    sid: String,
    edit_id: String,
    final_upload: bool,
) -> Result<(), String> {
    let snap = {
        let guard = edits.lock().unwrap();
        guard
            .sessions
            .get(&edit_id)
            .map(|s| (s.local.clone(), s.last_hash.clone()))
    };
    let Some((local, last_hash)) = snap else {
        return Ok(());
    };
    if final_upload {
        let cur = compute_sha256(&local)?;
        if cur != last_hash {
            let tx = job_tx(&registry, &sid)?;
            let out = sync_upload(&app, &tx, &edit_id, false).await?;
            if out.conflict {
                return Err("远端文件已被修改，未上传".to_string());
            }
        }
    }
    let mut guard = edits.lock().unwrap();
    if let Some(mut s) = guard.sessions.remove(&edit_id) {
        if let Some(c) = s.cancel.take() {
            let _ = c.send(());
        }
        let _ = std::fs::remove_dir_all(&s.dir);
    }
    Ok(())
}

#[tauri::command]
pub fn sftp_edit_list(edits: State<'_, Mutex<EditRegistry>>, sid: String) -> Vec<EditInfo> {
    let guard = edits.lock().unwrap();
    guard
        .sessions
        .iter()
        .filter(|(_, s)| s.sid == sid)
        .map(|(id, s)| s.info(id))
        .collect()
}

#[cfg(unix)]
fn shell_quote_unix(path: &str) -> String {
    format!("'{}'", path.replace('\'', "'\\''"))
}

#[cfg(not(unix))]
fn shell_quote_windows(path: &str) -> String {
    format!("\"{}\"", path.replace('"', "\\\""))
}

#[cfg(unix)]
fn build_editor_line(cmd: &str, path: &str) -> String {
    let quoted = shell_quote_unix(path);
    if cmd.contains("{file}") {
        cmd.replace("{file}", &quoted)
    } else {
        format!("{cmd} {quoted}")
    }
}

#[cfg(not(unix))]
fn build_editor_line(cmd: &str, path: &str) -> String {
    let quoted = shell_quote_windows(path);
    if cmd.contains("{file}") {
        cmd.replace("{file}", &quoted)
    } else {
        format!("{cmd} {quoted}")
    }
}

#[tauri::command]
pub fn open_with_editor(
    settings: State<'_, Mutex<crate::settings::AppSettings>>,
    path: String,
) -> Result<(), String> {
    let raw = settings.lock().unwrap().inner.edit_cmd.clone();
    let cmd = raw.trim();
    if cmd.is_empty() {
        return tauri_plugin_opener::open_path(&path, None::<&str>).map_err(|e| e.to_string());
    }
    let line = build_editor_line(cmd, &path);
    #[cfg(unix)]
    let spawned = std::process::Command::new("sh").arg("-c").arg(&line).spawn();
    #[cfg(windows)]
    let spawned = {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("cmd")
            .arg("/C")
            .arg(&line)
            .creation_flags(0x08000000)
            .spawn()
    };
    #[cfg(not(any(unix, windows)))]
    let spawned: std::io::Result<std::process::Child> = Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "当前平台不支持外部编辑器",
    ));
    let mut child = spawned.map_err(|e| e.to_string())?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// 用系统文件管理器打开本地路径：目录直接打开；文件定位到所在目录并尽量选中。
/// 各平台由 tauri-plugin-opener 分别调用 Explorer / Finder / FileManager1。
#[tauri::command]
pub async fn open_in_file_manager(path: String) -> Result<(), String> {
    let p = std::path::PathBuf::from(&path);
    match std::fs::metadata(&p) {
        Ok(m) if m.is_dir() => {
            tauri_plugin_opener::open_path(&p, None::<&str>).map_err(|e| e.to_string())
        }
        Ok(_) => match tauri_plugin_opener::reveal_item_in_dir(&p) {
            Ok(()) => Ok(()),
            Err(e) => {
                // 部分 Linux 文件管理器不支持 FileManager1，退回打开所在目录
                match p.parent() {
                    Some(parent) if !parent.as_os_str().is_empty() => {
                        tauri_plugin_opener::open_path(parent, None::<&str>).map_err(|e2| e2.to_string())
                    }
                    _ => Err(e.to_string()),
                }
            }
        },
        Err(e) => Err(format!("路径不存在或无法访问: {e}")),
    }
}


#[cfg(test)]
mod tests {
    use super::{bom_encoding, check_rev, encode_text, ext_lower, git_rel, glob_escape, image_mime, local_list, local_mkdir, looks_binary, make_snippet, parse_filter_patterns, parse_git_log, parse_grep_output, parse_name_status, parse_refs, parse_rg_output, regex_escape, shell_quote, trim_incomplete_utf8};
    use std::os::unix::fs::symlink;

    #[test]
    fn preview_sniffs_images_by_magic() {
        assert_eq!(
            image_mime("a.png", &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]),
            Some("image/png")
        );
        assert_eq!(image_mime("a.jpg", &[0xff, 0xd8, 0xff, 0xe0]), Some("image/jpeg"));
        assert_eq!(image_mime("a.gif", b"GIF89a...."), Some("image/gif"));
        assert_eq!(image_mime("a.webp", b"RIFF\x00\x00\x00\x00WEBPVP8 "), Some("image/webp"));
        assert_eq!(image_mime("a.ico", &[0x00, 0x00, 0x01, 0x00, 0x01, 0x00]), Some("image/x-icon"));
        assert_eq!(image_mime("a.avif", b"\x00\x00\x00\x20ftypavif"), Some("image/avif"));
        assert_eq!(
            image_mime("a.svg", b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"),
            Some("image/svg+xml")
        );
        assert_eq!(image_mime("noext", b"<svg/>"), None, "SVG 需要扩展名佐证");
        assert_eq!(image_mime("a.bmp", b"BM\x36\x00"), Some("image/bmp"));
        assert_eq!(image_mime("a.txt", b"BMW is a car"), None, "BM 两字节太弱，必须扩展名是 bmp");
        assert_eq!(image_mime("a.txt", b"hello world"), None);
    }

    #[test]
    fn preview_flags_binary_and_utf16() {
        assert!(looks_binary(b"abc\0def"));
        assert!(!looks_binary("纯文本".as_bytes()));
        let utf16le = [0xff, 0xfe, b'a', 0x00];
        assert!(!looks_binary(&utf16le), "UTF-16 BOM 文本不应判成二进制");
        assert_eq!(bom_encoding(&utf16le), Some("utf-16le"));
        assert_eq!(bom_encoding(&[0xfe, 0xff]), Some("utf-16be"));
        assert_eq!(bom_encoding(b"plain"), None);
    }

    #[test]
    fn preview_trims_partial_utf8() {
        let mut cut = "截断".as_bytes().to_vec();
        cut.truncate(cut.len() - 1);
        trim_incomplete_utf8(&mut cut);
        assert_eq!(cut, "截".as_bytes());

        let mut valid = b"ok".to_vec();
        trim_incomplete_utf8(&mut valid);
        assert_eq!(valid, b"ok");

        // 中间就是非法字节时不应把整段砍掉
        let mut bad = b"ok\xff".to_vec();
        trim_incomplete_utf8(&mut bad);
        assert_eq!(bad, b"ok\xff");
    }

    #[test]
    fn preview_ext_lower_handles_dots_and_dirs() {
        assert_eq!(ext_lower("/var/log/x.TXT"), "txt");
        assert_eq!(ext_lower("/home/u/.bashrc"), "");
        assert_eq!(ext_lower("/home/u/a.tar.gz"), "gz");
    }

    #[test]
    fn encode_text_handles_utf_bom_and_legacy() {
        assert_eq!(encode_text("hi", "utf-8", false).unwrap(), b"hi");
        assert_eq!(encode_text("hi", "utf-8", true).unwrap(), &[0xef, 0xbb, 0xbf, b'h', b'i']);
        assert_eq!(encode_text("hi", "utf-16le", true).unwrap(), &[0xff, 0xfe, b'h', 0, b'i', 0]);
        assert_eq!(encode_text("hi", "utf-16be", false).unwrap(), &[0, b'h', 0, b'i']);
        // “中文” 的 GBK 编码
        assert_eq!(encode_text("中文", "gbk", false).unwrap(), &[0xd6, 0xd0, 0xce, 0xc4]);
        // GBK 表示不了 emoji，应报错而不是静默替换
        assert!(encode_text("😀", "gbk", false).is_err());
        // GB18030 覆盖全部 Unicode
        assert!(encode_text("😀", "gb18030", false).is_ok());
        assert!(encode_text("hi", "not-a-real-encoding", false).is_err());
    }

    #[test]
    fn search_helpers_quote_and_parse() {
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(glob_escape("a*b?[c]"), "a\\*b\\?\\[c\\]");
        assert_eq!(regex_escape("a.b*"), "a\\.b\\*");
        assert_eq!(parse_filter_patterns(" *.TXT, *.java ,,"), vec!["*.txt".to_string(), "*.java".to_string()]);
        assert_eq!(make_snippet("  a\tb  "), "a\tb");

        let (hits, truncated) = parse_grep_output(b"/h/a.txt\x002:needle line\n/h/b.txt\x001:needle\n");
        assert!(!truncated);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].path, "/h/a.txt");
        assert_eq!(hits[0].line, Some(2));
        assert_eq!(hits[0].snippet.as_deref(), Some("needle line"));
        assert_eq!(hits[1].path, "/h/b.txt");
        assert_eq!(hits[1].line, Some(1));

        let rg = br#"{"type":"match","data":{"path":{"text":"/h/x.rs"},"line_number":3,"lines":{"text":"let x = 1;\n"}}}"#;
        let (hits, _) = parse_rg_output(rg);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "/h/x.rs");
        assert_eq!(hits[0].line, Some(3));
        assert_eq!(hits[0].snippet.as_deref(), Some("let x = 1;"));
    }

    #[test]
    fn local_list_treats_symlinked_dir_as_dir() {
        let dir = std::env::temp_dir().join(format!("lterm-locallist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(dir.join("afile.txt"), b"hi").unwrap();
        symlink(&target, dir.join("zdir")).unwrap(); // 指向目录的软链接
        symlink(dir.join("afile.txt"), dir.join("zfile")).unwrap(); // 指向文件的软链接
        symlink("/definitely-not-here-42", dir.join("zbroken")).unwrap(); // 断链

        let listed = local_list(dir.to_string_lossy().into_owned()).unwrap();
        let get = |n: &str| listed.iter().find(|e| e.name == n);

        let zd = get("zdir").expect("列表应含 zdir");
        assert!(zd.is_link && zd.is_dir, "指向目录的软链接应算目录（否则双击会走上传）");
        assert!(listed.iter().position(|e| e.name == "zdir").unwrap()
            < listed.iter().position(|e| e.name == "afile.txt").unwrap(),
            "软链接目录应与目录排在文件之前");

        let zf = get("zfile").expect("列表应含 zfile");
        assert!(zf.is_link && !zf.is_dir, "指向文件的软链接仍按文件");
        let zb = get("zbroken").expect("列表应含 zbroken");
        assert!(zb.is_link && !zb.is_dir, "断链按普通文件处理，不应报错");

        let td = get("target").expect("列表应含 target");
        assert!(td.is_dir && !td.is_link, "真目录不该被标成链接");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_mkdir_creates_and_rejects_dupes() {
        let root = std::env::temp_dir().join(format!("lterm-mkdir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let one = root.join("新建目录").to_string_lossy().into_owned();
        local_mkdir(one.clone()).unwrap();
        assert!(std::fs::metadata(&one).unwrap().is_dir());

        let dup = local_mkdir(one).unwrap_err();
        assert!(dup.contains("已存在"), "重名应给出可读错误，实得 {dup}");

        // 父目录不存在时不应静默建多级
        assert!(local_mkdir(root.join("a/b/c").to_string_lossy().into_owned()).is_err());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn parses_git_log_with_unit_separators() {
        let data = b"abc123\x1fabc\x1fdef456 ghi789\x1fAnn\x1fa@b.c\x1f1700000000\x1ffix it\x1fHEAD -> master, tag: v1.0\x1ffix it\n\nbody line\n\x1e\
                     def456\x1fdef\x1f\x1fBob\x1fb@b.c\x1f1700000100\x1fadd thing\x1f\x1fadd thing\n\x1e";
        let commits = parse_git_log(data);
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].hash, "abc123");
        assert_eq!(commits[0].short, "abc");
        assert_eq!(commits[0].parents, vec!["def456", "ghi789"]);
        assert_eq!(commits[0].author, "Ann");
        assert_eq!(commits[0].time, 1_700_000_000);
        assert_eq!(commits[0].subject, "fix it");
        assert_eq!(commits[0].refs, vec!["HEAD -> master", "tag: v1.0"]);
        assert_eq!(commits[0].message, "fix it\n\nbody line");
        assert_eq!(commits[1].subject, "add thing");
        assert!(commits[1].parents.is_empty());
        assert!(commits[1].refs.is_empty());
    }

    #[test]
    fn parses_git_refs_and_peels_annotated_tags() {
        let data = b"master\trefs/heads/master\tcommit\taaa\t\n\
                     v1.0\trefs/tags/v1.0\ttag\ttagobj\tccc\n\
                     light\trefs/tags/light\tcommit\tbbb\t\n\
                     origin/master\trefs/remotes/origin/master\tcommit\tddd\t\n\
                     origin/HEAD\trefs/remotes/origin/HEAD\tcommit\teee\t\n";
        let refs = parse_refs(data);
        assert_eq!(refs.len(), 4, "origin/HEAD 应被过滤");
        assert_eq!(refs[0].name, "master");
        assert_eq!(refs[0].kind, "branch");
        assert_eq!(refs[0].hash, "aaa");
        assert_eq!(refs[1].name, "light");
        assert_eq!(refs[1].kind, "tag");
        assert_eq!(refs[1].hash, "bbb");
        assert_eq!(refs[2].name, "v1.0");
        assert_eq!(refs[2].hash, "ccc", "annotated tag 应剥离到提交");
        assert_eq!(refs[3].kind, "remote");
    }

    #[test]
    fn parses_git_name_status_with_renames() {
        let data = b"M\tsrc/a.ts\nR100\told/name.ts\tnew/name.ts\nA\tadded.txt\nD\tgone.txt\n";
        let files = parse_name_status(data);
        assert_eq!(files.len(), 4);
        assert_eq!(files[0].status, "M");
        assert_eq!(files[0].path, "src/a.ts");
        assert_eq!(files[1].status, "R100");
        assert_eq!(files[1].old_path.as_deref(), Some("old/name.ts"));
        assert_eq!(files[1].path, "new/name.ts");
        assert_eq!(files[3].status, "D");
        assert_eq!(files[3].path, "gone.txt");
    }

    #[test]
    fn git_relative_path_must_stay_inside_root() {
        assert_eq!(git_rel("/srv/repo", "/srv/repo/src/a.rs").unwrap(), "src/a.rs");
        assert!(git_rel("/srv/repo", "/srv/repo2/a.rs").is_err());
        assert!(git_rel("/srv/repo", "/etc/passwd").is_err());
        assert!(git_rel("/srv/repo", "/srv/repo").is_err());
    }

    #[test]
    fn git_rev_rejects_option_like_values() {
        assert!(check_rev("abc123").is_ok());
        assert!(check_rev("--output=/tmp/x").is_err());
        assert!(check_rev("").is_err());
        assert!(check_rev("a b").is_err());
    }
}
