//! 真实 OpenSSH 端到端测试：需容器/目标环境有可用 sshd（含 sftp subsystem）。
//! 启用方式：LTERM_REAL_SSHD=1 LTERM_REAL_SSHD_KEY=/path/id_ed25519 LTERM_REAL_SSHD_USER=tester cargo test --test real_sshd
//! 本仓库配置：scripts/setup_test_sshd.sh 会把测试公钥写入 tester 用户 authorized_keys（端口 22 或 LTERM_REAL_SSHD_PORT）。
//! 私钥带口令时另加 LTERM_REAL_SSHD_KEY_PW=<口令>（把已授权的那把加个口令再指过来，就能覆盖加密私钥路径；
//! 路径支持 ~ 写法，用来验证展开逻辑）。

use lterm_lib::auth;
use lterm_lib::sftp::{download_core, download_tree, preview_core, remote_list, remote_remove, save_text_core, search_files_exec, search_text_exec, stat_core, upload_core, upload_tree};
use lterm_lib::store::{AuthMethod, ServerProfile};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use russh::client;
use russh::keys::PublicKeyOrCertificate;
use russh::ChannelMsg;
use russh_sftp::client::SftpSession;
use std::sync::Arc;
use tokio::sync::oneshot;

struct AcceptAll;
impl client::Handler for AcceptAll {
    type Error = russh::Error;
    async fn check_server_key(&mut self, _: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        Ok(true)
    }
}

fn enabled() -> Option<(String, u16, String, String)> {
    if std::env::var("LTERM_REAL_SSHD").ok().as_deref() != Some("1") {
        eprintln!("LTERM_REAL_SSHD != 1，跳过真实 sshd 测试");
        return None;
    }
    Some((
        std::env::var("LTERM_REAL_SSHD_HOST").unwrap_or_else(|_| "127.0.0.1".into()),
        std::env::var("LTERM_REAL_SSHD_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(22),
        std::env::var("LTERM_REAL_SSHD_USER").unwrap_or_else(|_| "tester".into()),
        std::env::var("LTERM_REAL_SSHD_KEY").unwrap_or_else(|_| {
            format!("{}/../scripts/testkeys/id_ed25519", env!("CARGO_MANIFEST_DIR"))
        }),
    ))
}

async fn connect_real() -> client::Handle<AcceptAll> {
    let (host, port, user, key) = enabled().expect("enabled");
    // 私钥带口令时用 LTERM_REAL_SSHD_KEY_PW 提供；把已授权的密钥加个口令再指过来即可覆盖这条路径
    let pw = std::env::var("LTERM_REAL_SSHD_KEY_PW").ok().filter(|s| !s.is_empty());
    let mut profile = ServerProfile {
        id: "real".into(),
        name: "real".into(),
        host: host.clone(),
        port,
        username: user.clone(),
        auth_method: AuthMethod::Key,
        protocol: Default::default(),
        rdp: Default::default(),
        icon: None,
        key_path: Some(key),
        remark: String::new(),
        group_tag: None,
        proxy_jump: None,
        created_at: 0,
        updated_at: 0,
    };
    let _ = &user;
    let mut handle = client::connect(
        Arc::new(client::Config::default()),
        (profile.host.clone(), profile.port),
        AcceptAll,
    )
    .await
    .expect("真实 sshd 连接失败");
    profile.username = user;
    auth::authenticate(&mut handle, &profile, pw)
        .await
        .expect("真实 sshd 密钥认证失败");
    let _ = profile;
    handle
}

async fn open_sftp(handle: &mut client::Handle<AcceptAll>) -> SftpSession {
    let channel = handle.channel_open_session().await.unwrap();
    channel.request_subsystem(true, "sftp").await.unwrap();
    SftpSession::new(channel.into_stream()).await.unwrap()
}

#[tokio::test]
async fn real_sftp_full_cycle() {
    if enabled().is_none() {
        return;
    }
    let mut handle = connect_real().await;
    let sftp = open_sftp(&mut handle).await;

    let home = sftp.canonicalize(".").await.unwrap();
    let dir = format!("{home}/lterm_sftp_test");
    let _ = remote_remove(&sftp, &dir, true).await;
    sftp.create_dir(&dir).await.unwrap();

    // 1) 上传 300KB 随机数据
    let tmp = std::env::temp_dir().join(format!("lterm-up-{}", std::process::id()));
    let payload: Vec<u8> = (0..300 * 1024).map(|i| (i * 7 + i / 251) as u8).collect();
    tokio::fs::write(&tmp, &payload).await.unwrap();
    let remote_file = format!("{dir}/rnd.bin");
    upload_core(&sftp, &tmp.to_string_lossy(), &remote_file, None, &mut |_, _| {})
        .await
        .unwrap();

    // 2) 目录列表应包含该文件且大小一致
    let entries = remote_list(&sftp, &dir).await.unwrap();
    let e = entries.iter().find(|x| x.name == "rnd.bin").expect("列表应含 rnd.bin");
    assert_eq!(e.size, payload.len() as u64);

    // 3) 下载回来比对
    let back = std::env::temp_dir().join(format!("lterm-dn-{}", std::process::id()));
    download_core(&sftp, &remote_file, &back.to_string_lossy(), None, &mut |_, _| {})
        .await
        .unwrap();
    assert_eq!(tokio::fs::read(&back).await.unwrap(), payload);

    // 4) 重命名 + 递归删除
    let renamed = format!("{dir}/rnd2.bin");
    sftp.rename(&remote_file, &renamed).await.unwrap();
    let entries = remote_list(&sftp, &dir).await.unwrap();
    assert!(entries.iter().any(|x| x.name == "rnd2.bin"));
    remote_remove(&sftp, &dir, true).await.unwrap();
    assert!(sftp.read_dir(&dir).await.is_err(), "测试目录应已递归删除");

    tokio::fs::remove_file(&tmp).await.ok();
    tokio::fs::remove_file(&back).await.ok();
}

#[tokio::test]
async fn real_sftp_preview_text_and_image() {
    if enabled().is_none() {
        return;
    }
    let mut handle = connect_real().await;
    let sftp = open_sftp(&mut handle).await;

    let home = sftp.canonicalize(".").await.unwrap();
    let dir = format!("{home}/lterm_preview_test");
    let _ = remote_remove(&sftp, &dir, true).await;
    sftp.create_dir(&dir).await.unwrap();

    let tmp = std::env::temp_dir().join(format!("lterm-preview-{}", std::process::id()));
    tokio::fs::create_dir_all(&tmp).await.unwrap();

    async fn put(sftp: &SftpSession, tmp: &std::path::Path, dir: &str, name: &str, data: &[u8]) -> String {
        let local = tmp.join(name);
        tokio::fs::write(&local, data).await.unwrap();
        let remote = format!("{dir}/{name}");
        upload_core(sftp, &local.to_string_lossy(), &remote, None, &mut |_, _| {})
            .await
            .unwrap();
        remote
    }

    // 文本按原字节 base64 返回，前端再解码；截断标记只在大文件出现
    let text = "fn main() {\n    println!(\"你好\");\n}\n";
    let remote = put(&sftp, &tmp, &dir, "main.rs", text.as_bytes()).await;
    let p = preview_core(&sftp, &remote).await.unwrap();
    assert_eq!(p.kind, "text");
    assert!(!p.truncated);
    assert_eq!(p.size, Some(text.len() as u64));
    assert_eq!(B64.decode(&p.data).unwrap(), text.as_bytes());

    // NUL 字节判为二进制，不再把内容塞回前端
    let remote = put(&sftp, &tmp, &dir, "blob.bin", b"abc\0def").await;
    let p = preview_core(&sftp, &remote).await.unwrap();
    assert_eq!(p.kind, "binary");
    assert!(p.data.is_empty());

    // 图片按魔数识别，不依赖扩展名
    let png = b"\x89PNG\r\n\x1a\nrest".to_vec();
    let remote = put(&sftp, &tmp, &dir, "pic.dat", &png).await;
    let p = preview_core(&sftp, &remote).await.unwrap();
    assert_eq!(p.kind, "image");
    assert_eq!(p.mime.as_deref(), Some("image/png"));
    assert_eq!(B64.decode(&p.data).unwrap(), png);

    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg"/>"#.to_vec();
    let remote = put(&sftp, &tmp, &dir, "logo.svg", &svg).await;
    let p = preview_core(&sftp, &remote).await.unwrap();
    assert_eq!(p.kind, "image");
    assert_eq!(p.mime.as_deref(), Some("image/svg+xml"));

    // UTF-16LE BOM 文本不应被 NUL 判成二进制
    let mut utf16 = vec![0xff, 0xfe];
    for u in "hi".encode_utf16() {
        utf16.extend_from_slice(&u.to_le_bytes());
    }
    let remote = put(&sftp, &tmp, &dir, "u16.txt", &utf16).await;
    let p = preview_core(&sftp, &remote).await.unwrap();
    assert_eq!(p.kind, "text");
    assert_eq!(p.encoding_hint.as_deref(), Some("utf-16le"));

    // 超过 1 MiB 的文本只回前 1 MiB，并标记截断
    let big = "a".repeat(1024 * 1024 + 10);
    let remote = put(&sftp, &tmp, &dir, "big.log", big.as_bytes()).await;
    let p = preview_core(&sftp, &remote).await.unwrap();
    assert_eq!(p.kind, "text");
    assert!(p.truncated);
    assert_eq!(B64.decode(&p.data).unwrap().len(), 1024 * 1024);

    remote_remove(&sftp, &dir, true).await.unwrap();
    tokio::fs::remove_dir_all(&tmp).await.ok();
}

#[tokio::test]
async fn real_sftp_preview_save_roundtrip() {
    if enabled().is_none() {
        return;
    }
    let mut handle = connect_real().await;
    let sftp = open_sftp(&mut handle).await;

    let home = sftp.canonicalize(".").await.unwrap();
    let dir = format!("{home}/lterm_save_test");
    let _ = remote_remove(&sftp, &dir, true).await;
    sftp.create_dir(&dir).await.unwrap();
    let remote = format!("{dir}/note.txt");
    let original = b"hello\n";
    let tmp = std::env::temp_dir().join(format!("lterm-save-{}", std::process::id()));
    tokio::fs::write(&tmp, original).await.unwrap();
    upload_core(&sftp, &tmp.to_string_lossy(), &remote, None, &mut |_, _| {})
        .await
        .unwrap();

    let p = preview_core(&sftp, &remote).await.unwrap();
    assert_eq!(p.kind, "text");
    let expect_mtime = p.mtime;
    let expect_size = p.size.unwrap();

    let updated = b"hello\nworld\n";
    let ok = save_text_core(&sftp, &remote, updated.to_vec(), expect_mtime, expect_size, false)
        .await
        .unwrap();
    assert!(!ok.conflict);
    let p2 = preview_core(&sftp, &remote).await.unwrap();
    assert_eq!(B64.decode(&p2.data).unwrap(), updated);

    // 用过期的快照再保存应返回冲突且不改文件
    let stale = save_text_core(&sftp, &remote, b"overwrite".to_vec(), expect_mtime, expect_size, false)
        .await
        .unwrap();
    assert!(stale.conflict, "mtime/size 不符时应报冲突");
    let p3 = preview_core(&sftp, &remote).await.unwrap();
    assert_eq!(B64.decode(&p3.data).unwrap(), updated, "冲突时不应写入");

    // force 覆盖
    let forced = save_text_core(&sftp, &remote, b"forced\n".to_vec(), expect_mtime, expect_size, true)
        .await
        .unwrap();
    assert!(!forced.conflict);
    let p4 = preview_core(&sftp, &remote).await.unwrap();
    assert_eq!(B64.decode(&p4.data).unwrap(), b"forced\n");

    remote_remove(&sftp, &dir, true).await.unwrap();
    tokio::fs::remove_file(&tmp).await.ok();
}

#[tokio::test]
async fn real_sftp_search_files_and_text() {
    if enabled().is_none() {
        return;
    }
    let mut handle = connect_real().await;
    let sftp = open_sftp(&mut handle).await;

    let home = sftp.canonicalize(".").await.unwrap();
    let dir = format!("{home}/lterm_search_test");
    let _ = remote_remove(&sftp, &dir, true).await;
    sftp.create_dir(&dir).await.unwrap();
    sftp.create_dir(&format!("{dir}/sub")).await.unwrap();

    let tmp = std::env::temp_dir().join(format!("lterm-search-{}", std::process::id()));
    tokio::fs::create_dir_all(&tmp).await.unwrap();
    async fn put(sftp: &SftpSession, tmp: &std::path::Path, remote: &str, name: &str, data: &[u8]) {
        let local = tmp.join(name);
        tokio::fs::write(&local, data).await.unwrap();
        upload_core(sftp, &local.to_string_lossy(), remote, None, &mut |_, _| {})
            .await
            .unwrap();
    }

    put(&sftp, &tmp, &format!("{dir}/hello.txt"), "hello.txt", b"alpha\nneedle line\nomega\n").await;
    put(&sftp, &tmp, &format!("{dir}/multi.txt"), "multi.txt", b"needle one\nno\nneedle two\n").await;
    put(&sftp, &tmp, &format!("{dir}/sub/inner.java"), "inner.java", b"class X { String s = \"needle\"; }\n").await;
    put(&sftp, &tmp, &format!("{dir}/skip.md"), "skip.md", b"needle in md\n").await;
    put(&sftp, &tmp, &format!("{dir}/blob.bin"), "blob.bin", b"\x00needle\x00").await;
    // “中文命中\n” 的 GBK 字节
    put(&sftp, &tmp, &format!("{dir}/gbk.txt"), "gbk.txt", &[0xd6, 0xd0, 0xce, 0xc4, 0xc3, 0xfc, 0xd6, 0xd0, 0x0a]).await;

    // 完整路径定位用的 stat
    let info = stat_core(&sftp, &dir).await.unwrap();
    assert!(info.is_dir);
    assert_eq!(info.name, "lterm_search_test");
    let info = stat_core(&sftp, &format!("{dir}/hello.txt")).await.unwrap();
    assert!(!info.is_dir);
    assert_eq!(info.name, "hello.txt");

    let cancel = std::sync::atomic::AtomicBool::new(false);

    let found = search_files_exec(&sftp, &handle, &dir, "hello", false, false, true, &cancel).await.unwrap();
    assert_eq!(found.hits.len(), 1);
    assert_eq!(found.hits[0].name, "hello.txt");
    // 文件名匹配同样支持大小写与完整匹配
    assert_eq!(search_files_exec(&sftp, &handle, &dir, "HELLO", true, false, true, &cancel).await.unwrap().hits.len(), 0);
    assert_eq!(search_files_exec(&sftp, &handle, &dir, "HELLO", false, false, true, &cancel).await.unwrap().hits.len(), 1);
    assert_eq!(search_files_exec(&sftp, &handle, &dir, "hello", false, true, true, &cancel).await.unwrap().hits.len(), 0);
    assert_eq!(search_files_exec(&sftp, &handle, &dir, "hello.txt", false, true, true, &cancel).await.unwrap().hits.len(), 1);
    // 非递归时不应进入 sub/
    assert_eq!(search_files_exec(&sftp, &handle, &dir, "inner", false, false, false, &cancel).await.unwrap().hits.len(), 0);
    assert_eq!(search_files_exec(&sftp, &handle, &dir, "inner", false, false, true, &cancel).await.unwrap().hits.len(), 1);

    // 默认只搜文本 + 过滤 *.txt,*.java：skip.md、gbk.txt 的 GBK 字节与二进制 blob.bin 都不应命中
    let found = search_text_exec(&sftp, &handle, &dir, "needle", "*.txt,*.java", false, false, false, "utf-8", true, &cancel).await.unwrap();
    assert_eq!(found.hits.len(), 4, "hello(1)+multi(2)+inner(1)");
    let hello = found.hits.iter().find(|h| h.name == "hello.txt").unwrap();
    assert_eq!(hello.line, Some(2));
    assert_eq!(hello.snippet.as_deref(), Some("needle line"));
    let multi: Vec<_> = found.hits.iter().filter(|h| h.name == "multi.txt").collect();
    assert_eq!(multi.len(), 2, "同一文件的全部命中都要返回");
    assert_eq!(multi[0].line, Some(1));
    assert_eq!(multi[1].line, Some(3));
    assert_eq!(found.hits.iter().filter(|h| h.name == "inner.java").count(), 1);

    // 大小写 / 整词
    assert_eq!(search_text_exec(&sftp, &handle, &dir, "NEEDLE", "*.txt,*.java", false, true, false, "utf-8", true, &cancel).await.unwrap().hits.len(), 0);
    assert_eq!(search_text_exec(&sftp, &handle, &dir, "need", "*.txt,*.java", false, false, true, "utf-8", true, &cancel).await.unwrap().hits.len(), 0);
    assert_eq!(search_text_exec(&sftp, &handle, &dir, "needle", "*.txt,*.java", false, false, true, "utf-8", true, &cancel).await.unwrap().hits.len(), 4);

    // 指定 GBK 后可以搜到中文；按 UTF-8 解则搜不到（非 UTF-8 需要 rg，环境没有则跳过）
    match search_text_exec(&sftp, &handle, &dir, "中文", "gbk.txt", false, false, false, "gbk", true, &cancel).await {
        Ok(o) => {
            assert_eq!(o.hits.len(), 1);
            assert_eq!(o.hits[0].line, Some(1));
        }
        Err(e) if e.contains("ripgrep") => eprintln!("跳过 GBK 用例：环境未安装 ripgrep"),
        Err(e) => panic!("GBK 搜索失败: {e}"),
    }
    assert_eq!(search_text_exec(&sftp, &handle, &dir, "中文", "gbk.txt", false, false, false, "utf-8", true, &cancel).await.unwrap().hits.len(), 0);

    // 显式包含二进制并只过滤 *.bin
    let found = search_text_exec(&sftp, &handle, &dir, "needle", "*.bin", true, false, false, "utf-8", true, &cancel).await.unwrap();
    assert_eq!(found.hits.len(), 1);
    assert_eq!(found.hits[0].name, "blob.bin");
    assert_eq!(found.hits[0].line, Some(1));

    remote_remove(&sftp, &dir, true).await.unwrap();
    tokio::fs::remove_dir_all(&tmp).await.ok();
}

#[tokio::test]
async fn real_sftp_transfer_cancel() {
    if enabled().is_none() {
        return;
    }
    let mut handle = connect_real().await;
    let sftp = open_sftp(&mut handle).await;
    let home = sftp.canonicalize(".").await.unwrap();
    let tmp = std::env::temp_dir().join(format!("lterm-cancel-{}", std::process::id()));
    tokio::fs::write(&tmp, vec![0u8; 5 * 1024 * 1024]).await.unwrap();

    let (tx, rx) = oneshot::channel::<()>();
    let _ = tx.send(()); // 立刻取消
    let remote_file = format!("{home}/lterm_should_not_exist.bin");
    let r = upload_core(
        &sftp,
        &tmp.to_string_lossy(),
        &remote_file,
        Some(&mut { rx }),
        &mut |_, _| {},
    )
    .await;
    assert_eq!(r.err().as_deref(), Some("已取消"));
    let _ = remote_remove(&sftp, &remote_file, false).await;
    tokio::fs::remove_file(&tmp).await.ok();
}

#[tokio::test]
async fn real_sftp_tree_transfer() {
    if enabled().is_none() {
        return;
    }
    let mut handle = connect_real().await;
    let sftp = open_sftp(&mut handle).await;

    // 本地构造目录树: root/a.txt, root/sub/b.bin, root/sub/deep/c.txt
    let stamp = std::process::id();
    let root = std::env::temp_dir().join(format!("lterm-tree-{stamp}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("sub/deep")).unwrap();
    let files: Vec<(&str, Vec<u8>)> = vec![
        ("a.txt", b"alpha".to_vec()),
        ("sub/b.bin", (0..4096u32).map(|i| i as u8).collect()),
        ("sub/deep/c.txt", b"deep-content".to_vec()),
    ];
    for (rel, data) in &files {
        let p = root.join(rel);
        tokio::fs::write(&p, data).await.unwrap();
    }

    let home = sftp.canonicalize(".").await.unwrap();
    let dest = format!("{home}/lterm_tree_test");
    let _ = remote_remove(&sftp, &dest, true).await;

    // 递归上传
    let mut last = (0u64, 0u64);
    upload_tree(&sftp, &root.to_string_lossy(), &dest, None, &mut |d, t| last = (d, t))
        .await
        .unwrap();
    let total: u64 = files.iter().map(|f| f.1.len() as u64).sum();
    assert_eq!(last, (total, total), "进度应为累计字节");

    // 远端逐层校验
    let entries = remote_list(&sftp, &dest).await.unwrap();
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"a.txt") && names.contains(&"sub"), "远端应有 a.txt 与 sub");
    let mut rd = sftp.read_dir(format!("{dest}/sub/deep")).await.unwrap();
    let deep_names: Vec<String> = rd.by_ref().map(|e| e.file_name()).collect();
    assert_eq!(deep_names, vec!["c.txt".to_string()]);
    let mut rf = sftp.open(format!("{dest}/sub/b.bin")).await.unwrap();
    use tokio::io::AsyncReadExt;
    let mut got = Vec::new();
    rf.read_to_end(&mut got).await.unwrap();
    assert_eq!(got, files[1].1);

    // 递归下载回来比对
    let back = std::env::temp_dir().join(format!("lterm-tree-back-{stamp}"));
    let _ = std::fs::remove_dir_all(&back);
    download_tree(&sftp, &dest, &back.to_string_lossy(), None, &mut |_, _| {})
        .await
        .unwrap();
    for (rel, data) in &files {
        assert_eq!(tokio::fs::read(back.join(rel)).await.unwrap(), *data, "{rel} 内容不一致");
    }

    // 取消整个目录传输
    let (tx, rx) = oneshot::channel::<()>();
    let _ = tx.send(());
    let dest2 = format!("{home}/lterm_tree_cancel");
    let r = upload_tree(&sftp, &root.to_string_lossy(), &dest2, Some(&mut { rx }), &mut |_, _| {}).await;
    assert_eq!(r.err().as_deref(), Some("已取消"));

    let _ = remote_remove(&sftp, &dest, true).await;
    let _ = remote_remove(&sftp, &dest2, true).await;
    std::fs::remove_dir_all(&root).ok();
    std::fs::remove_dir_all(&back).ok();
}

#[tokio::test]
async fn real_pty_roundtrip() {
    if enabled().is_none() {
        return;
    }
    let mut handle = connect_real().await;
    let channel = handle.channel_open_session().await.unwrap();
    channel.request_pty(true, "xterm-256color", 80, 24, 0, 0, &[]).await.unwrap();
    channel.request_shell(true).await.unwrap();
    let (mut rx, tx) = channel.split();
    tx.data_bytes(b"echo LTERM_REAL_MARKER\r".to_vec()).await.unwrap();
    let got = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        let mut out: Vec<u8> = Vec::new();
        while let Some(msg) = rx.wait().await {
            if let ChannelMsg::Data { ref data } = msg {
                out.extend_from_slice(&data[..]);
                if String::from_utf8_lossy(&out).contains("LTERM_REAL_MARKER") {
                    return true;
                }
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(got, "真实 sshd PTY 回显失败");
}

/// 权限位往返：上传带 x 位的文件 → 远端应保留 x；下载回来 → 本地仍是 0755
#[cfg(unix)]
#[tokio::test]
async fn sftp_preserves_mode() {
    use std::os::unix::fs::PermissionsExt;
    if enabled().is_none() {
        return;
    }
    let mut handle = connect_real().await;
    let sftp = open_sftp(&mut handle).await;

    let stamp = std::process::id();
    let src = std::env::temp_dir().join(format!("lterm-mode-{stamp}-src"));
    let back = std::env::temp_dir().join(format!("lterm-mode-{stamp}-back"));
    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(&back);
    std::fs::write(&src, "#!/bin/sh\necho hi\n").unwrap();
    std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o755)).unwrap();

    let home = sftp.canonicalize(".").await.unwrap();
    let remote = format!("{home}/lterm_mode_test");
    let _ = remote_remove(&sftp, &remote, false).await;

    upload_core(&sftp, &src.to_string_lossy(), &remote, None, &mut |_, _| {})
        .await
        .unwrap();
    let rmeta = sftp.metadata(&remote).await.unwrap();
    let rmode = rmeta.permissions.unwrap_or(0) & 0o777;
    assert_eq!(rmode & 0o111, 0o111, "上传后远端应保留可执行位，实得 {rmode:#o}");

    download_core(&sftp, &remote, &back.to_string_lossy(), None, &mut |_, _| {})
        .await
        .unwrap();
    let lmode = std::fs::metadata(&back).unwrap().permissions().mode() & 0o7777;
    assert_eq!(lmode, 0o755, "下载回来权限位应与源文件一致");

    // 两列的数据源：远端列表带 mode，本地列表带 mode + 所有者
    let listed = remote_list(&sftp, &home).await.unwrap();
    let ren = listed.iter().find(|e| e.name == "lterm_mode_test").expect("远端列表应含该文件");
    assert_eq!(ren.mode.unwrap_or(0) & 0o111, 0o111, "remote_list 应带出可执行位");
    let locals = lterm_lib::sftp::local_list(std::env::temp_dir().to_string_lossy().into_owned())
        .unwrap()
        .into_iter()
        .find(|e| e.path == src.to_string_lossy())
        .expect("本地列表应含该文件");
    assert_eq!(locals.mode, Some(0o755), "local_list 应带出权限位");
    assert!(locals.user.as_deref().is_some_and(|u| !u.is_empty()), "local_list 应带出所有者");

    let _ = remote_remove(&sftp, &remote, false).await;
    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(&back);
}

/// 指向目录的软链接：应识别为目录（能双击进入、与目录排在一起），断链按文件处理
#[tokio::test]
async fn real_sftp_symlinked_dir_counts_as_dir() {
    if enabled().is_none() {
        return;
    }
    let mut handle = connect_real().await;
    let sftp = open_sftp(&mut handle).await;
    let home = sftp.canonicalize(".").await.unwrap();
    let dir = format!("{home}/lterm_sftp_link");
    let _ = remote_remove(&sftp, &dir, true).await;
    sftp.create_dir(&dir).await.unwrap();
    let inner = format!("{dir}/inner");
    sftp.create_dir(&inner).await.unwrap();

    // 造软链接：SSH_FXP_SYMLINK 的两个参数顺序各家实现相反，先按 (链接, 目标) 试，
    // 用 read_link 验证是否真的是我们要的链接，不对就换顺序
    async fn make_link(sftp: &SftpSession, link: &str, target: &str) {
        let _ = sftp.symlink(link.to_string(), target.to_string()).await;
        if sftp.read_link(link.to_string()).await.ok().as_deref() == Some(target) {
            return;
        }
        let _ = sftp.remove_file(link.to_string()).await;
        sftp.symlink(target.to_string(), link.to_string()).await.unwrap();
        assert_eq!(
            sftp.read_link(link.to_string()).await.ok().as_deref(),
            Some(target),
            "两种参数顺序都造不出软链接"
        );
    }

    let linkdir = format!("{dir}/linkdir");
    make_link(&sftp, &linkdir, "inner").await;
    let broken = format!("{dir}/broken");
    make_link(&sftp, &broken, "nowhere-that-exists").await;

    let tmp = std::env::temp_dir().join(format!("lterm-link-{}", std::process::id()));
    std::fs::write(&tmp, b"hi").unwrap();
    upload_core(&sftp, &tmp.to_string_lossy(), &format!("{dir}/afile.txt"), None, &mut |_, _| {})
        .await
        .unwrap();

    let entries = remote_list(&sftp, &dir).await.unwrap();
    let get = |n: &str| entries.iter().find(|e| e.name == n);
    let ld = get("linkdir").expect("列表应含 linkdir");
    assert!(ld.is_link, "应识别出这一项本身是软链接");
    assert!(ld.is_dir, "指向目录的软链接应算目录，否则双击进不去");
    let br = get("broken").expect("列表应含 broken");
    assert!(br.is_link && !br.is_dir, "断链按普通文件处理即可");

    let pos = |n: &str| entries.iter().position(|e| e.name == n).unwrap();
    assert!(pos("linkdir") < pos("afile.txt"), "软链接目录应排在文件前（和目录一组）");
    assert!(pos("inner") < pos("afile.txt") && pos("linkdir") < pos("afile.txt"));

    let _ = remote_remove(&sftp, &dir, true).await;
    let _ = std::fs::remove_file(&tmp);
}

/// exit 关标签的协议前提：OpenSSH 退出时序是 Data → EOF → exit-status → Close，
/// EOF 之后必须继续读，才能拿到 ExitStatus（session.rs 靠它判定正常退出）。
#[tokio::test]
async fn real_exit_status_after_eof() {
    if enabled().is_none() {
        return;
    }
    let mut handle = connect_real().await;
    let channel = handle.channel_open_session().await.unwrap();
    channel.request_pty(true, "xterm-256color", 80, 24, 0, 0, &[]).await.unwrap();
    channel.request_shell(true).await.unwrap();
    let (mut rx, tx) = channel.split();
    tx.data_bytes(b"exit\r".to_vec()).await.unwrap();
    let mut normal_exit = false;
    let mut saw_eof_before_exit = false;
    let done = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            match rx.wait().await {
                Some(ChannelMsg::Eof) => {
                    if !normal_exit {
                        saw_eof_before_exit = true;
                    }
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => {
                    assert_eq!(exit_status, 0, "exit 正常退出码应为 0");
                    normal_exit = true;
                }
                Some(ChannelMsg::Close) | None => break,
                Some(_) => {}
            }
        }
    })
    .await;
    assert!(done.is_ok(), "等待通道关闭超时");
    assert!(saw_eof_before_exit, "真实 OpenSSH 应在 exit-status 之前先发 EOF");
    assert!(normal_exit, "EOF 之后必须还能读到 ExitStatus，否则 exit 不会自动关标签");
}
