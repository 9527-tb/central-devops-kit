//! MySQL 代理：本地明文 MySQL，上游按配置做 SSL / 客户端证书。
//!
//! 本地客户端不需要证书。代理在远端握手声明支持 SSL 时，先向上游发送 SSL Request，
//! 再用配置的 CA、客户端证书和私钥完成 TLS，然后转发认证与后续报文。
//! 用户名、密码、数据库不由代理注入，仍由连接方（例如 platform）自己认证。

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};

const CLIENT_COMPRESS: u32 = 0x0000_0020;
const CLIENT_SSL: u32 = 0x0000_0800;
const CLIENT_PROTOCOL_41: u32 = 0x0000_0200;
const MAX_LOGS: usize = 800;

#[derive(Clone, Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct MysqlProxyConfig {
    #[serde(default = "default_listen_host")]
    pub listen_host: String,
    #[serde(default)]
    pub listen_port: u16,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub ssl_ca: String,
    #[serde(default)]
    pub ssl_cert: String,
    #[serde(default)]
    pub ssl_key: String,
    #[serde(default = "default_true")]
    pub reject_unauthorized: bool,
    #[serde(default = "default_true")]
    pub upstream_ssl: bool,
    #[serde(default)]
    pub iap_enabled: bool,
    #[serde(default)]
    pub iap_vm: String,
    #[serde(default)]
    pub iap_zone: String,
    #[serde(default)]
    pub iap_project: String,
    #[serde(default)]
    pub tunnel_local_port: u16,
}

fn default_listen_host() -> String {
    "127.0.0.1".into()
}
fn default_true() -> bool {
    true
}

impl Default for MysqlProxyConfig {
    fn default() -> Self {
        Self {
            listen_host: default_listen_host(),
            listen_port: 0,
            host: String::new(),
            port: 0,
            ssl_ca: String::new(),
            ssl_cert: String::new(),
            ssl_key: String::new(),
            reject_unauthorized: true,
            upstream_ssl: true,
            iap_enabled: false,
            iap_vm: String::new(),
            iap_zone: String::new(),
            iap_project: String::new(),
            tunnel_local_port: 0,
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MysqlProxyLog {
    pub time: String,
    pub tone: String,
    pub text: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MysqlProxyStatus {
    pub running: bool,
    pub listen_host: String,
    pub listen_port: u16,
    pub remote_host: String,
    pub remote_port: u16,
    pub connections: u64,
}

struct Running {
    stop: Arc<AtomicBool>,
    listen_host: String,
    listen_port: u16,
    remote_host: String,
    remote_port: u16,
    sockets: Arc<Mutex<Vec<TcpStream>>>,
    connections: Arc<AtomicU64>,
    tunnel: Option<TunnelProc>,
}

struct Hub {
    running: Option<Running>,
    logs: VecDeque<MysqlProxyLog>,
}

static HUB: Mutex<Hub> = Mutex::new(Hub {
    running: None,
    logs: VecDeque::new(),
});

fn config_path() -> Result<PathBuf, String> {
    Ok(crate::platform::config_dir()?.join("mysql-proxy.json"))
}

pub fn load_config() -> Result<MysqlProxyConfig, String> {
    let path = config_path()?;
    if !path.is_file() {
        return Ok(MysqlProxyConfig::default());
    }
    let text = fs::read_to_string(&path).map_err(|e| format!("读取 MySQL 代理配置失败: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("解析 MySQL 代理配置失败: {e}"))
}

pub fn save_config(config: &MysqlProxyConfig) -> Result<(), String> {
    let path = config_path()?;
    let text = serde_json::to_string_pretty(config).map_err(|e| format!("序列化配置失败: {e}"))?;
    fs::write(&path, text).map_err(|e| format!("保存 MySQL 代理配置失败: {e}"))?;
    Ok(())
}

fn now_hms() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // 本地时区用平台的 localtime。Windows 没有 localtime_r，要用 localtime_s。
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let t = secs as libc::time_t;
    #[cfg(unix)]
    let ok = unsafe { !libc::localtime_r(&t, &mut tm).is_null() };
    #[cfg(windows)]
    let ok = unsafe { libc::localtime_s(&mut tm, &t) == 0 };
    #[cfg(not(any(unix, windows)))]
    let ok = false;
    if ok {
        format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
    } else {
        let s = secs % 86400;
        format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
    }
}

fn push_log(app: Option<&AppHandle>, tone: &str, text: impl Into<String>) {
    let line = MysqlProxyLog {
        time: now_hms(),
        tone: tone.to_string(),
        text: text.into(),
    };
    if let Ok(mut hub) = HUB.lock() {
        hub.logs.push_back(line.clone());
        while hub.logs.len() > MAX_LOGS {
            hub.logs.pop_front();
        }
    }
    if let Some(app) = app {
        let _ = app.emit("mysql-proxy-log", &line);
    }
}

pub fn logs() -> Vec<MysqlProxyLog> {
    HUB.lock()
        .map(|hub| hub.logs.iter().cloned().collect())
        .unwrap_or_default()
}

pub fn clear_logs() {
    if let Ok(mut hub) = HUB.lock() {
        hub.logs.clear();
    }
}

pub fn status() -> MysqlProxyStatus {
    if let Ok(hub) = HUB.lock() {
        if let Some(run) = hub.running.as_ref() {
            return MysqlProxyStatus {
                running: !run.stop.load(Ordering::SeqCst),
                listen_host: run.listen_host.clone(),
                listen_port: run.listen_port,
                remote_host: run.remote_host.clone(),
                remote_port: run.remote_port,
                connections: run.connections.load(Ordering::SeqCst),
            };
        }
    }
    MysqlProxyStatus {
        running: false,
        listen_host: String::new(),
        listen_port: 0,
        remote_host: String::new(),
        remote_port: 0,
        connections: 0,
    }
}


struct TunnelProc {
    child: std::process::Child,
}

fn find_gcloud() -> Result<PathBuf, String> {
    let mut candidates = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            candidates.push(dir.join("gcloud"));
            candidates.push(dir.join("gcloud.cmd"));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let home = PathBuf::from(home);
        candidates.push(home.join("software/google-cloud-sdk/bin/gcloud"));
        candidates.push(home.join("google-cloud-sdk/bin/gcloud"));
    }
    candidates.push(PathBuf::from("/opt/homebrew/share/google-cloud-sdk/bin/gcloud"));
    candidates.push(PathBuf::from("/usr/local/share/google-cloud-sdk/bin/gcloud"));
    candidates.push(PathBuf::from("/usr/lib/google-cloud-sdk/bin/gcloud"));
    for path in candidates {
        if path.is_file() {
            return Ok(path);
        }
    }
    Err("找不到 gcloud。请确认 Google Cloud SDK 已安装，并且 gcloud 在 PATH 中。".into())
}

pub fn tunnel_args(config: &MysqlProxyConfig) -> Vec<String> {
    let mut args = vec![
        "compute".into(),
        "ssh".into(),
        config.iap_vm.trim().to_string(),
        "--zone".into(),
        config.iap_zone.trim().to_string(),
        "--tunnel-through-iap".into(),
    ];
    let project = config.iap_project.trim();
    if !project.is_empty() {
        args.push(format!("--project={project}"));
    }
    args.push("--".into());
    args.push("-N".into());
    args.push("-L".into());
    args.push(format!(
        "{}:{}:{}",
        config.tunnel_local_port,
        config.host.trim(),
        config.port
    ));
    args
}

fn port_in_use(port: u16) -> bool {
    TcpListener::bind(("127.0.0.1", port)).is_err()
}

fn start_tunnel(app: Option<&AppHandle>, config: &MysqlProxyConfig) -> Result<TunnelProc, String> {
    if port_in_use(config.tunnel_local_port) {
        return Err(format!("隧道本地端口 {} 已被占用", config.tunnel_local_port));
    }
    let gcloud = find_gcloud()?;
    let args = tunnel_args(config);
    push_log(
        app,
        "out",
        format!("正在启动 IAP 隧道：{} {}", gcloud.display(), args.join(" ")),
    );

    let mut cmd = std::process::Command::new(&gcloud);
    cmd.args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().map_err(|e| format!("无法启动 gcloud：{e}"))?;
    let output = Arc::new(Mutex::new(String::new()));
    for pipe in [
        child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>),
        child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>),
    ] {
        let Some(mut pipe) = pipe else { continue };
        let output = output.clone();
        let app = app.cloned();
        thread::spawn(move || {
            let mut buf = [0u8; 1024];
            let mut pending = String::new();
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        pending.push_str(&String::from_utf8_lossy(&buf[..n]));
                        while let Some(pos) = pending.find('\n') {
                            let line = pending[..pos].trim().to_string();
                            pending = pending[pos + 1..].to_string();
                            if line.is_empty() {
                                continue;
                            }
                            if let Ok(mut all) = output.lock() {
                                all.push_str(&line);
                                all.push('\n');
                            }
                            push_log(app.as_ref(), "out", format!("gcloud: {line}"));
                        }
                    }
                    Err(_) => break,
                }
            }
        });
    }

    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        if EXITING.load(Ordering::SeqCst) {
            let mut tunnel = TunnelProc { child };
            stop_tunnel(&mut tunnel);
            return Err("应用正在退出，已取消启动".into());
        }
        if let Ok(Some(status)) = child.try_wait() {
            thread::sleep(Duration::from_millis(200));
            let detail = output.lock().map(|s| s.trim().to_string()).unwrap_or_default();
            let mut tunnel = TunnelProc { child };
            stop_tunnel(&mut tunnel);
            return Err(format!(
                "gcloud 已退出（{status}）{}",
                if detail.is_empty() { String::new() } else { format!("：{detail}") }
            ));
        }
        if TcpStream::connect_timeout(
            &std::net::SocketAddr::from(([127, 0, 0, 1], config.tunnel_local_port)),
            Duration::from_millis(300),
        )
        .is_ok()
        {
            push_log(
                app,
                "ok",
                format!(
                    "IAP 隧道已就绪：127.0.0.1:{} → {}:{}",
                    config.tunnel_local_port,
                    config.host.trim(),
                    config.port
                ),
            );
            return Ok(TunnelProc { child });
        }
        if std::time::Instant::now() >= deadline {
            let detail = output.lock().map(|s| s.trim().to_string()).unwrap_or_default();
            let mut tunnel = TunnelProc { child };
            stop_tunnel(&mut tunnel);
            return Err(format!(
                "等待隧道本地端口 {} 监听超时{}",
                config.tunnel_local_port,
                if detail.is_empty() { String::new() } else { format!("：{detail}") }
            ));
        }
        thread::sleep(Duration::from_millis(250));
    }
}

fn stop_tunnel(tunnel: &mut TunnelProc) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(tunnel.child.id() as i32), libc::SIGTERM);
    }
    let _ = tunnel.child.kill();
    let _ = tunnel.child.wait();
}

static STARTING: AtomicBool = AtomicBool::new(false);
static EXITING: AtomicBool = AtomicBool::new(false);

struct StartGuard;

impl Drop for StartGuard {
    fn drop(&mut self) {
        STARTING.store(false, Ordering::SeqCst);
    }
}

pub fn shutdown_on_exit() {
    EXITING.store(true, Ordering::SeqCst);
    let _ = stop(None);
    // 后台启动中的隧道在退出时也要清理。
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while STARTING.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    let _ = stop(None);
}

fn validate(config: &MysqlProxyConfig) -> Result<(), String> {
    if config.listen_host.trim().is_empty() {
        return Err("本地监听地址不能为空".into());
    }
    if config.host.trim().is_empty() {
        return Err("远程 host 不能为空".into());
    }
    if config.listen_port == 0 || config.port == 0 {
        return Err("端口必须在 1–65535 之间".into());
    }
    if config.iap_enabled {
        if config.iap_vm.trim().is_empty() {
            return Err("启用 IAP 隧道时需要填写堡垒机 VM".into());
        }
        if config.iap_zone.trim().is_empty() {
            return Err("启用 IAP 隧道时需要填写 zone".into());
        }
        if config.tunnel_local_port == 0 {
            return Err("启用 IAP 隧道时需要填写隧道本地端口".into());
        }
        if config.tunnel_local_port == config.listen_port {
            return Err("隧道本地端口不能和代理本地监听端口相同".into());
        }
    }
    if config.upstream_ssl {
        let cert = config.ssl_cert.trim();
        let key = config.ssl_key.trim();
        if cert.is_empty() != key.is_empty() {
            return Err("客户端证书和私钥需要同时填写".into());
        }
        if config.reject_unauthorized && config.ssl_ca.trim().is_empty() {
            return Err("开启证书校验时需要填写服务器 CA 证书路径".into());
        }
        for (label, path) in [
            ("服务器 CA", config.ssl_ca.trim()),
            ("客户端证书", cert),
            ("客户端私钥", key),
        ] {
            if !path.is_empty() && !std::path::Path::new(path).is_file() {
                return Err(format!("{label}文件不存在：{path}"));
            }
        }
    }
    Ok(())
}

pub fn start(app: Option<AppHandle>, config: MysqlProxyConfig) -> Result<MysqlProxyStatus, String> {
    if STARTING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("代理正在启动，请稍候".into());
    }
    let _guard = StartGuard;
    if EXITING.load(Ordering::SeqCst) {
        return Err("应用正在退出，已取消启动".into());
    }
    let result = start_inner(app, config);
    if EXITING.load(Ordering::SeqCst) {
        let _ = stop(None);
        return Err("应用正在退出，已取消启动".into());
    }
    result
}

fn start_inner(app: Option<AppHandle>, config: MysqlProxyConfig) -> Result<MysqlProxyStatus, String> {
    validate(&config)?;
    {
        let hub = HUB.lock().map_err(|_| "代理状态锁定失败".to_string())?;
        if hub.running.as_ref().is_some_and(|r| !r.stop.load(Ordering::SeqCst)) {
            return Err("代理已在运行，请先停止".into());
        }
    }
    save_config(&config)?;

    let listen_host = config.listen_host.trim().to_string();
    let remote_host = config.host.trim().to_string();
    let listener = TcpListener::bind((listen_host.as_str(), config.listen_port)).map_err(|e| {
        format!(
            "无法监听 {}:{}：{e}",
            listen_host, config.listen_port
        )
    })?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("设置监听失败：{e}"))?;

    let stop = Arc::new(AtomicBool::new(false));
    let sockets = Arc::new(Mutex::new(Vec::new()));
    let connections = Arc::new(AtomicU64::new(0));
    let tls = match if config.upstream_ssl {
        build_tls(&config).map(|cfg| Some(Arc::new(cfg)))
    } else {
        Ok(None)
    } {
        Ok(tls) => tls,
        Err(e) => return Err(e),
    };

    let mut tunnel = None;
    let mut upstream_host = remote_host.clone();
    let mut upstream_port = config.port;
    if config.iap_enabled {
        match start_tunnel(app.as_ref(), &config) {
            Ok(proc) => {
                tunnel = Some(proc);
                upstream_host = "127.0.0.1".into();
                upstream_port = config.tunnel_local_port;
            }
            Err(e) => {
                push_log(app.as_ref(), "error", format!("IAP 隧道启动失败：{e}"));
                return Err(e);
            }
        }
    }

    {
        let mut hub = HUB.lock().map_err(|_| "代理状态锁定失败".to_string())?;
        hub.running = Some(Running {
            stop: stop.clone(),
            listen_host: listen_host.clone(),
            listen_port: config.listen_port,
            remote_host: remote_host.clone(),
            remote_port: config.port,
            sockets: sockets.clone(),
            connections: connections.clone(),
            tunnel,
        });
    }

    push_log(app.as_ref(),
        "ok",
        format!(
            "代理已启动：{}:{} → {}:{}",
            listen_host, config.listen_port, upstream_host, upstream_port
        ),
    );
    if config.upstream_ssl {
        push_log(app.as_ref(),
            "out",
            format!(
                "上游 SSL 已启用，证书校验{}。本地客户端使用普通 MySQL，不需要证书。",
                if config.reject_unauthorized { "开启" } else { "关闭" }
            ),
        );
    } else {
        push_log(app.as_ref(), "warn", "上游 SSL 已关闭，按明文转发 MySQL 协议。");
    }
    let remote_port = upstream_port;
    let remote_host = upstream_host;
    let app_loop = app.clone();
    thread::spawn(move || {
        accept_loop(
            app_loop,
            listener,
            stop,
            sockets,
            connections,
            remote_host,
            remote_port,
            tls,
        );
    });
    Ok(status())
}

pub fn stop(app: Option<&AppHandle>) -> Result<MysqlProxyStatus, String> {
    let running = {
        let mut hub = HUB.lock().map_err(|_| "代理状态锁定失败".to_string())?;
        hub.running.take()
    };
    if let Some(mut run) = running {
        run.stop.store(true, Ordering::SeqCst);
        if let Ok(mut list) = run.sockets.lock() {
            for s in list.drain(..) {
                let _ = s.shutdown(Shutdown::Both);
            }
        }
        if let Some(mut tunnel) = run.tunnel.take() {
            stop_tunnel(&mut tunnel);
            push_log(app, "out", "IAP 隧道已停止");
        }
        // 唤醒阻塞中的 accept：非阻塞轮询会看到 stop。
        push_log(app,
            "out",
            format!(
                "代理已停止：{}:{}",
                run.listen_host, run.listen_port
            ),
        );
    }
    Ok(status())
}

fn accept_loop(
    app: Option<AppHandle>,
    listener: TcpListener,
    stop: Arc<AtomicBool>,
    sockets: Arc<Mutex<Vec<TcpStream>>>,
    connections: Arc<AtomicU64>,
    remote_host: String,
    remote_port: u16,
    tls: Option<Arc<rustls::ClientConfig>>,
) {
    let mut next_id = 1u64;
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((client, addr)) => {
                let id = next_id;
                next_id += 1;
                connections.fetch_add(1, Ordering::SeqCst);
                if let Ok(clone) = client.try_clone() {
                    if let Ok(mut list) = sockets.lock() {
                        list.push(clone);
                    }
                }
                push_log(app.as_ref(), "out", format!("#{id} 本地客户端接入 {addr}"));
                let app2 = app.clone();
                let stop2 = stop.clone();
                let sockets2 = sockets.clone();
                let connections2 = connections.clone();
                let host = remote_host.clone();
                let tls2 = tls.clone();
                thread::spawn(move || {
                    let client_shutdown = client.try_clone().ok();
                    let result = handle_client(
                        app2.as_ref(),
                        id,
                        client,
                        &host,
                        remote_port,
                        tls2.as_deref(),
                        &stop2,
                        &sockets2,
                    );
                    if let Err(e) = result {
                        push_log(app2.as_ref(), "error", format!("#{id} {e}"));
                    }
                    if let Some(s) = client_shutdown {
                        let _ = s.shutdown(Shutdown::Both);
                    }
                    connections2.fetch_sub(1, Ordering::SeqCst);
                    push_log(app2.as_ref(), "out", format!("#{id} 连接结束"));
                });
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(80));
            }
            Err(e) => {
                if !stop.load(Ordering::SeqCst) {
                    push_log(app.as_ref(), "error", format!("接受连接失败：{e}"));
                }
                thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

fn track(sockets: &Arc<Mutex<Vec<TcpStream>>>, stream: &TcpStream) {
    if let Ok(clone) = stream.try_clone() {
        if let Ok(mut list) = sockets.lock() {
            list.push(clone);
        }
    }
}

fn handle_client(
    app: Option<&AppHandle>,
    id: u64,
    mut client: TcpStream,
    remote_host: &str,
    remote_port: u16,
    tls: Option<&rustls::ClientConfig>,
    stop: &AtomicBool,
    sockets: &Arc<Mutex<Vec<TcpStream>>>,
) -> Result<(), String> {
    client
        .set_nonblocking(false)
        .map_err(|e| format!("设置本地连接失败：{e}"))?;
    let _ = client.set_nodelay(true);
    let mut remote = TcpStream::connect((remote_host, remote_port))
        .map_err(|e| format!("连接上游 {remote_host}:{remote_port} 失败：{e}"))?;
    let _ = remote.set_nodelay(true);
    track(sockets, &remote);
    push_log(app,
        "out",
        format!("#{id} 已连接上游 {remote_host}:{remote_port}"),
    );

    let (gseq, greeting) = read_packet(&mut remote).map_err(|e| format!("读取上游握手失败：{e}"))?;
    if greeting.first() == Some(&0xff) {
        let _ = write_packet(&mut client, gseq, &greeting);
        return Err(format!("上游拒绝连接：{}", err_text(&greeting)));
    }
    let server_caps = greeting_capabilities(&greeting).unwrap_or(0);
    let mut local_greeting = greeting.clone();
    strip_local_capabilities(&mut local_greeting);
    write_packet(&mut client, gseq, &local_greeting)
        .map_err(|e| format!("向本地客户端发送握手失败：{e}"))?;

    let (cseq, mut client_resp) =
        read_packet(&mut client).map_err(|e| format!("读取本地握手响应失败：{e}"))?;
    if client_resp.len() == 32 && client_capabilities(&client_resp) & CLIENT_SSL != 0 {
        return Err("本地客户端请求了 SSL。请让 platform 关闭证书配置（不要设置 DB_SSL_CERTS_FOLDER_PATH），直接用普通 MySQL 连接本地端口。".into());
    }
    clear_client_compress(&mut client_resp);

    let mut upstream: Upstream = Upstream::Plain(remote);
    let mut ssl_used = false;
    if let Some(tls_cfg) = tls {
        if server_caps & CLIENT_SSL != 0 {
            let ssl_req = ssl_request_payload(client_capabilities(&client_resp), client_resp.get(8).copied().unwrap_or(33));
            if let Upstream::Plain(ref mut plain) = upstream {
                write_packet(plain, gseq.wrapping_add(1), &ssl_req)
                    .map_err(|e| format!("发送 SSL Request 失败：{e}"))?;
                let plain = match std::mem::replace(&mut upstream, Upstream::Closed) {
                    Upstream::Plain(s) => s,
                    _ => return Err("上游状态异常".into()),
                };
                let tls_stream = upgrade_tls(plain, tls_cfg, remote_host)
                    .map_err(|e| format!("上游 TLS 握手失败：{e}"))?;
                upstream = Upstream::Tls(tls_stream);
                ssl_used = true;
                push_log(app, "ok", format!("#{id} 上游 TLS 已建立"));
            }
        } else {
            push_log(app,
                "warn",
                format!("#{id} 上游握手未声明 SSL，改为明文连接上游"),
            );
        }
    }
    let upstream_seq = if ssl_used {
        cseq.wrapping_add(1)
    } else {
        cseq
    };
    upstream
        .write_packet(upstream_seq, &client_resp)
        .map_err(|e| format!("转发握手响应失败：{e}"))?;

    let scramble = greeting_scramble(&greeting);
    relay(app, id, client, upstream, ssl_used, stop, scramble)
}

enum Upstream {
    Plain(TcpStream),
    Tls(rustls::StreamOwned<rustls::ClientConnection, TcpStream>),
    Closed,
}

impl Upstream {
    fn read_packet(&mut self) -> io::Result<(u8, Vec<u8>)> {
        match self {
            Upstream::Plain(s) => read_packet(s),
            Upstream::Tls(s) => read_packet(s),
            Upstream::Closed => Err(io::Error::new(io::ErrorKind::NotConnected, "closed")),
        }
    }
    fn write_packet(&mut self, seq: u8, payload: &[u8]) -> io::Result<()> {
        match self {
            Upstream::Plain(s) => write_packet(s, seq, payload),
            Upstream::Tls(s) => write_packet(s, seq, payload),
            Upstream::Closed => Err(io::Error::new(io::ErrorKind::NotConnected, "closed")),
        }
    }
    fn try_clone_tcp(&self) -> Option<TcpStream> {
        match self {
            Upstream::Plain(s) => s.try_clone().ok(),
            Upstream::Tls(s) => s.sock.try_clone().ok(),
            Upstream::Closed => None,
        }
    }
    fn shutdown(&self) {
        if let Some(s) = self.try_clone_tcp() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

fn set_nb(stream: &TcpStream, nb: bool) {
    let _ = stream.set_nonblocking(nb);
}

fn upstream_tcp(upstream: &Upstream) -> Option<TcpStream> {
    upstream.try_clone_tcp()
}

/// 单线程轮询两端，避免读写互相占锁。
fn relay(
    app: Option<&AppHandle>,
    id: u64,
    mut client: TcpStream,
    mut upstream: Upstream,
    ssl_used: bool,
    stop: &AtomicBool,
    scramble: Vec<u8>,
) -> Result<(), String> {
    set_nb(&client, true);
    if let Some(tcp) = upstream_tcp(&upstream) {
        set_nb(&tcp, true);
    }
    let mut handshake_done = !ssl_used;
    let mut from_client = Vec::new();
    let mut from_server = Vec::new();
    let mut client_eof = false;
    let mut server_eof = false;
    let mut s2c_delta: i16 = if ssl_used { -1 } else { 0 };
    let mut c2s_delta: i16 = if ssl_used { 1 } else { 0 };
    let mut auth_bridge = AuthBridge::None;
    let mut rsa_key: Option<rsa::PrivateKey> = None;
    let mut server_full_auth_seq: u8 = 0;

    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let mut progressed = false;

        if !client_eof {
            match read_available(&mut client, &mut from_client) {
                Ok(ReadState::Eof) => client_eof = true,
                Ok(ReadState::Progressed) => progressed = true,
                Ok(ReadState::Idle) => {}
                Err(e) if is_normal_close(&e) => client_eof = true,
                Err(e) => return Err(format!("读取本地客户端失败：{e}")),
            }
        }
        if !server_eof {
            let read = match &mut upstream {
                Upstream::Plain(s) => read_available(s, &mut from_server),
                Upstream::Tls(s) => read_available(s, &mut from_server),
                Upstream::Closed => Ok(ReadState::Eof),
            };
            match read {
                Ok(ReadState::Eof) => server_eof = true,
                Ok(ReadState::Progressed) => progressed = true,
                Ok(ReadState::Idle) => {}
                Err(e) if is_normal_close(&e) => server_eof = true,
                Err(e) => return Err(format!("读取上游失败：{e}")),
            }
        }

        while let Some((seq, payload)) = take_packet(&mut from_client) {
            progressed = true;
            if ssl_used && !handshake_done && matches!(auth_bridge, AuthBridge::WaitKeyRequest) && payload == [0x02] {
                let key = {
                    use rsa::Generate;
                    rsa::PrivateKey::generate()
                };
                let pem = rsa::pkcs8::EncodePublicKey::to_public_key_pem(&key.to_public_key(), rsa::pkcs8::LineEnding::LF)
                    .map_err(|e| format!("导出认证公钥失败：{e}"))?;
                let mut more = Vec::with_capacity(1 + pem.len());
                more.push(0x01);
                more.extend_from_slice(pem.as_bytes());
                let local_seq = seq.wrapping_add(1);
                write_all_plain(&mut client, local_seq, &more)
                    .map_err(|e| format!("向本地客户端发送认证公钥失败：{e}"))?;
                rsa_key = Some(key);
                auth_bridge = AuthBridge::WaitEncrypted;
                push_log(app, "out", format!("#{id} 本地客户端请求认证公钥，代理已代为应答"));
                continue;
            }
            if ssl_used && !handshake_done && matches!(auth_bridge, AuthBridge::WaitEncrypted) {
                let key = rsa_key.as_ref().ok_or_else(|| "认证密钥丢失".to_string())?;
                let plain = decrypt_auth_password(key, &payload, &scramble)
                    .map_err(|e| format!("解密本地认证密码失败：{e}"))?;
                let out_seq = server_full_auth_seq.wrapping_add(1);
                write_all_upstream(&mut upstream, out_seq, &plain)
                    .map_err(|e| format!("转发认证密码失败：{e}"))?;
                auth_bridge = AuthBridge::None;
                rsa_key = None;
                // 本地多了一轮公钥请求和应答，之后服务端序号映射要补回 2。
                s2c_delta += 2;
                c2s_delta -= 2;
                push_log(app, "out", format!("#{id} 已把本地加密密码转为上游 TLS 内的明文认证"));
                continue;
            }
            let out_seq = if handshake_done {
                seq
            } else {
                seq.wrapping_add(c2s_delta as u8)
            };
            write_all_upstream(&mut upstream, out_seq, &payload)
                .map_err(|e| format!("写入上游失败：{e}"))?;
        }

        while let Some((seq, payload)) = take_packet(&mut from_server) {
            progressed = true;
            let in_handshake = ssl_used && !handshake_done;
            let out_seq = if in_handshake {
                seq.wrapping_add(s2c_delta as u8)
            } else {
                seq
            };
            write_all_plain(&mut client, out_seq, &payload)
                .map_err(|e| format!("写入本地客户端失败：{e}"))?;
            if in_handshake && payload == [0x01, 0x04] {
                auth_bridge = AuthBridge::WaitKeyRequest;
                server_full_auth_seq = seq;
            }
            if in_handshake && is_handshake_end(&payload) {
                handshake_done = true;
                if payload.first() == Some(&0xff) {
                    push_log(app,
                        "error",
                        format!("#{id} 上游认证失败：{}", err_text(&payload)),
                    );
                } else {
                    push_log(app, "ok", format!("#{id} 认证完成，开始转发查询"));
                }
            }
        }

        if client_eof && server_eof {
            break;
        }
        if client_eof && from_client.is_empty() && server_eof {
            break;
        }
        if (client_eof && from_client.is_empty()) && (server_eof && from_server.is_empty()) {
            break;
        }
        // 一端关闭后，另一端也结束，避免半开连接一直占着。
        if client_eof || server_eof {
            if !progressed {
                break;
            }
        }
        if !progressed {
            thread::sleep(Duration::from_millis(8));
        }
    }
    let _ = client.shutdown(Shutdown::Both);
    upstream.shutdown();
    Ok(())
}

enum ReadState {
    Progressed,
    Idle,
    Eof,
}

fn is_normal_close(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset | io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionAborted
    ) || e.to_string().contains("close_notify")
}

fn read_available<R: Read>(r: &mut R, buf: &mut Vec<u8>) -> io::Result<ReadState> {
    let mut tmp = [0u8; 16 * 1024];
    match r.read(&mut tmp) {
        Ok(0) => Ok(ReadState::Eof),
        Ok(n) => {
            buf.extend_from_slice(&tmp[..n]);
            Ok(ReadState::Progressed)
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut => {
            Ok(ReadState::Idle)
        }
        Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(ReadState::Idle),
        Err(e) => Err(e),
    }
}

fn take_packet(buf: &mut Vec<u8>) -> Option<(u8, Vec<u8>)> {
    if buf.len() < 4 {
        return None;
    }
    let len = u32::from_le_bytes([buf[0], buf[1], buf[2], 0]) as usize;
    if buf.len() < 4 + len {
        return None;
    }
    let seq = buf[3];
    let payload = buf[4..4 + len].to_vec();
    buf.drain(..4 + len);
    Some((seq, payload))
}

fn write_all_plain(client: &mut TcpStream, seq: u8, payload: &[u8]) -> io::Result<()> {
    let mut encoded = Vec::new();
    write_packet(&mut encoded, seq, payload)?;
    write_all_nb(client, &encoded)
}

fn write_all_upstream(upstream: &mut Upstream, seq: u8, payload: &[u8]) -> io::Result<()> {
    let mut encoded = Vec::new();
    write_packet(&mut encoded, seq, payload)?;
    match upstream {
        Upstream::Plain(s) => write_all_nb(s, &encoded),
        Upstream::Tls(s) => write_all_nb(s, &encoded),
        Upstream::Closed => Err(io::Error::new(io::ErrorKind::NotConnected, "closed")),
    }
}

fn write_all_nb<W: Write>(w: &mut W, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        match w.write(data) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "write zero")),
            Ok(n) => data = &data[n..],
            Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut => {
                thread::sleep(Duration::from_millis(4));
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    loop {
        match w.flush() {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(4));
            }
            Err(e) => return Err(e),
        }
    }
}


enum AuthBridge {
    None,
    WaitKeyRequest,
    WaitEncrypted,
}

fn greeting_scramble(payload: &[u8]) -> Vec<u8> {
    let mut i = 1usize;
    while i < payload.len() && payload[i] != 0 {
        i += 1;
    }
    i += 1;
    i += 4;
    if i + 8 > payload.len() {
        return Vec::new();
    }
    let mut scramble = payload[i..i + 8].to_vec();
    i += 8;
    i += 1;
    if i + 2 > payload.len() {
        return scramble;
    }
    let lower = u16::from_le_bytes([payload[i], payload[i + 1]]) as u32;
    i += 2;
    if lower & CLIENT_PROTOCOL_41 == 0 {
        return scramble;
    }
    i += 1 + 2 + 2;
    if i >= payload.len() {
        return scramble;
    }
    let auth_len = payload[i] as usize;
    i += 1;
    i += 10;
    if i >= payload.len() {
        return scramble;
    }
    let part2_len = auth_len.saturating_sub(8).max(13).min(payload.len() - i);
    let mut part2 = payload[i..i + part2_len].to_vec();
    if part2.last() == Some(&0) {
        part2.pop();
    }
    scramble.extend_from_slice(&part2);
    scramble
}

fn decrypt_auth_password(
    key: &rsa::PrivateKey,
    encrypted: &[u8],
    scramble: &[u8],
) -> Result<Vec<u8>, String> {
    if encrypted.is_empty() || encrypted == [0] {
        return Ok(vec![0]);
    }
    let decrypted = key
        .oaep_decrypt::<sha1::Sha1>(encrypted)
        .map_err(|e| format!("{e}"))?;
    if scramble.is_empty() {
        return Err("缺少握手随机数".into());
    }
    let mut plain: Vec<u8> = decrypted
        .iter()
        .enumerate()
        .map(|(i, b)| b ^ scramble[i % scramble.len()])
        .collect();
    if plain.last() != Some(&0) {
        plain.push(0);
    }
    Ok(plain)
}

fn is_handshake_end(payload: &[u8]) -> bool {
    matches!(payload.first(), Some(0x00) | Some(0xff))
}

fn err_text(payload: &[u8]) -> String {
    if payload.len() < 3 || payload[0] != 0xff {
        return "错误包".into();
    }
    let code = u16::from_le_bytes([payload[1], payload[2]]);
    let mut msg = &payload[3..];
    if msg.first() == Some(&b'#') && msg.len() >= 6 {
        msg = &msg[6..];
    }
    format!("{code} {}", String::from_utf8_lossy(msg))
}

fn read_packet<R: Read>(r: &mut R) -> io::Result<(u8, Vec<u8>)> {
    let mut header = [0u8; 4];
    r.read_exact(&mut header)?;
    let len = u32::from_le_bytes([header[0], header[1], header[2], 0]) as usize;
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Ok((header[3], payload))
}

fn write_packet<W: Write>(w: &mut W, seq: u8, payload: &[u8]) -> io::Result<()> {
    let mut offset = 0;
    let mut seq = seq;
    loop {
        let chunk = (payload.len() - offset).min(0xff_ffff);
        let len = chunk as u32;
        let header = [
            (len & 0xff) as u8,
            ((len >> 8) & 0xff) as u8,
            ((len >> 16) & 0xff) as u8,
            seq,
        ];
        w.write_all(&header)?;
        w.write_all(&payload[offset..offset + chunk])?;
        offset += chunk;
        if chunk < 0xff_ffff {
            break;
        }
        seq = seq.wrapping_add(1);
        if offset == payload.len() {
            // 恰好 0xffffff 时还要再发一个空包
            let header = [0, 0, 0, seq];
            w.write_all(&header)?;
            break;
        }
    }
    w.flush()
}

fn greeting_capabilities(payload: &[u8]) -> Option<u32> {
    let mut i = 1usize;
    while i < payload.len() && payload[i] != 0 {
        i += 1;
    }
    i += 1; // NUL
    i += 4; // thread id
    i += 8; // scramble
    i += 1; // filler
    if i + 2 > payload.len() {
        return None;
    }
    let lower = u16::from_le_bytes([payload[i], payload[i + 1]]) as u32;
    let mut caps = lower;
    if lower & CLIENT_PROTOCOL_41 != 0 {
        let upper_at = i + 2 + 1 + 2;
        if upper_at + 2 <= payload.len() {
            let upper = u16::from_le_bytes([payload[upper_at], payload[upper_at + 1]]) as u32;
            caps |= upper << 16;
        }
    }
    Some(caps)
}

fn strip_local_capabilities(payload: &mut [u8]) {
    let mut i = 1usize;
    while i < payload.len() && payload[i] != 0 {
        i += 1;
    }
    i += 1;
    i += 4;
    i += 8;
    i += 1;
    if i + 2 > payload.len() {
        return;
    }
    let mut lower = u16::from_le_bytes([payload[i], payload[i + 1]]);
    lower &= !(CLIENT_SSL as u16);
    lower &= !(CLIENT_COMPRESS as u16);
    let bytes = lower.to_le_bytes();
    payload[i] = bytes[0];
    payload[i + 1] = bytes[1];
}

fn client_capabilities(payload: &[u8]) -> u32 {
    if payload.len() < 4 {
        return 0;
    }
    u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]])
}

fn clear_client_compress(payload: &mut [u8]) {
    if payload.len() < 4 {
        return;
    }
    let mut caps = client_capabilities(payload);
    caps &= !CLIENT_COMPRESS;
    let bytes = caps.to_le_bytes();
    payload[..4].copy_from_slice(&bytes);
}

fn ssl_request_payload(server_caps: u32, charset: u8) -> Vec<u8> {
    // 不要把服务端声明的压缩算法位原样带回。MySQL 8.4 若看到 zstd 位，会按压缩级别解析后续字节。
    const CLIENT_ZSTD_COMPRESSION_ALGORITHM: u32 = 1 << 26;
    let mut caps = server_caps | CLIENT_SSL | CLIENT_PROTOCOL_41;
    caps &= !CLIENT_COMPRESS;
    caps &= !CLIENT_ZSTD_COMPRESSION_ALGORITHM;
    caps &= !0x0800_0000; // CLIENT_QUERY_ATTRIBUTES，否则后续查询会被当成带属性而判为畸形包
    let mut payload = Vec::with_capacity(32);
    payload.extend_from_slice(&caps.to_le_bytes());
    payload.extend_from_slice(&(16u32 * 1024 * 1024).to_le_bytes());
    payload.push(charset);
    payload.extend_from_slice(&[0u8; 23]);
    payload
}

fn upgrade_tls(
    stream: TcpStream,
    config: &rustls::ClientConfig,
    remote_host: &str,
) -> Result<rustls::StreamOwned<rustls::ClientConnection, TcpStream>, String> {
    let name = rustls::pki_types::ServerName::try_from(remote_host.to_string())
        .unwrap_or_else(|_| rustls::pki_types::ServerName::try_from("localhost").unwrap());
    let conn = rustls::ClientConnection::new(Arc::new(config.clone()), name)
        .map_err(|e| e.to_string())?;
    let mut tls = rustls::StreamOwned::new(conn, stream);
    while tls.conn.is_handshaking() {
        tls.conn
            .complete_io(&mut tls.sock)
            .map_err(|e| e.to_string())?;
    }
    Ok(tls)
}

fn build_tls(config: &MysqlProxyConfig) -> Result<rustls::ClientConfig, String> {
    let mut roots = rustls::RootCertStore::empty();
    let ca_path = config.ssl_ca.trim();
    if !ca_path.is_empty() {
        let file = fs::File::open(ca_path).map_err(|e| format!("读取 CA 失败：{e}"))?;
        let mut reader = io::BufReader::new(file);
        let certs = rustls_pemfile::certs(&mut reader)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("解析 CA 失败：{e}"))?;
        if certs.is_empty() {
            return Err("CA 文件里没有证书".into());
        }
        for cert in certs {
            roots
                .add(cert)
                .map_err(|e| format!("加入 CA 失败：{e}"))?;
        }
    }

    let builder = rustls::ClientConfig::builder();
    let builder = if config.reject_unauthorized {
        if roots.is_empty() {
            return Err("开启证书校验时需要服务器 CA".into());
        }
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(ChainVerifier { roots }))
    } else {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoVerify))
    };

    let cert_path = config.ssl_cert.trim();
    let key_path = config.ssl_key.trim();
    if !cert_path.is_empty() && !key_path.is_empty() {
        let cert_file = fs::File::open(cert_path).map_err(|e| format!("读取客户端证书失败：{e}"))?;
        let mut cert_reader = io::BufReader::new(cert_file);
        let certs = rustls_pemfile::certs(&mut cert_reader)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("解析客户端证书失败：{e}"))?;
        if certs.is_empty() {
            return Err("客户端证书文件里没有证书".into());
        }
        let key_file = fs::File::open(key_path).map_err(|e| format!("读取客户端私钥失败：{e}"))?;
        let mut key_reader = io::BufReader::new(key_file);
        let key = rustls_pemfile::private_key(&mut key_reader)
            .map_err(|e| format!("解析客户端私钥失败：{e}"))?
            .ok_or_else(|| "客户端私钥文件里没有私钥".to_string())?;
        builder
            .with_client_auth_cert(certs, key)
            .map_err(|e| format!("加载客户端证书失败：{e}"))
    } else {
        Ok(builder.with_no_client_auth())
    }
}

#[derive(Debug)]
struct ChainVerifier {
    roots: rustls::RootCertStore,
}

impl rustls::client::danger::ServerCertVerifier for ChainVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let cert = webpki::EndEntityCert::try_from(end_entity)
            .map_err(|e| rustls::Error::General(format!("服务器证书无效：{e}")))?;
        cert.verify_for_usage(
            webpki::ALL_VERIFICATION_ALGS,
            &self.roots.roots,
            intermediates,
            now,
            webpki::KeyUsage::server_auth(),
            None,
            None,
        )
        .map_err(|e| rustls::Error::General(format!("服务器证书校验失败：{e}")))?;
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[derive(Debug)]
struct NoVerify;

impl rustls::client::danger::ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_greeting(caps_lower: u16) -> Vec<u8> {
        let mut p = Vec::new();
        p.push(10);
        p.extend_from_slice(b"8.0.36");
        p.push(0);
        p.extend_from_slice(&1u32.to_le_bytes());
        p.extend_from_slice(b"12345678");
        p.push(0);
        p.extend_from_slice(&caps_lower.to_le_bytes());
        p.push(33);
        p.extend_from_slice(&0u16.to_le_bytes());
        p.extend_from_slice(&0u16.to_le_bytes());
        p.push(21);
        p.extend_from_slice(&[0u8; 10]);
        p.extend_from_slice(b"123456789012");
        p.push(0);
        p.extend_from_slice(b"caching_sha2_password");
        p.push(0);
        p
    }

    #[test]
    fn loads_legacy_config_with_login_notes() {
        let cfg: MysqlProxyConfig = serde_json::from_str(
            r#"{"listenHost":"127.0.0.1","listenPort":14001,"host":"10.0.0.8","port":14003,"user":"legacy","database":"legacy_db","password":"legacy"}"#,
        ).expect("legacy config should load");
        assert_eq!(cfg.listen_port, 14001);
        assert_eq!(cfg.host, "10.0.0.8");
        assert_eq!(cfg.port, 14003);
        let saved = serde_json::to_value(&cfg).unwrap();
        assert!(saved.get("user").is_none());
        assert!(saved.get("database").is_none());
    }

    #[test]
    fn tunnel_command_uses_configured_values() {
        let config = MysqlProxyConfig {
            listen_host: "127.0.0.1".into(),
            listen_port: 14001,
            host: "10.0.0.8".into(),
            port: 3307,
            ssl_ca: String::new(),
            ssl_cert: String::new(),
            ssl_key: String::new(),
            reject_unauthorized: true,
            upstream_ssl: true,
            iap_enabled: true,
            iap_vm: "bastion-vm".into(),
            iap_zone: "zone-a".into(),
            iap_project: "demo-project".into(),
            tunnel_local_port: 14002,
        };
        let args = tunnel_args(&config);
        assert_eq!(
            args,
            vec![
                "compute",
                "ssh",
                "bastion-vm",
                "--zone",
                "zone-a",
                "--tunnel-through-iap",
                "--project=demo-project",
                "--",
                "-N",
                "-L",
                "14002:10.0.0.8:3307",
            ]
        );
        assert_ne!(config.tunnel_local_port, config.listen_port);
        let mut no_project = config.clone();
        no_project.iap_project.clear();
        let args = tunnel_args(&no_project);
        assert!(!args.iter().any(|a| a.starts_with("--project=")));
    }

    #[test]
    fn strips_ssl_and_compress_from_greeting() {
        let caps = (CLIENT_PROTOCOL_41 | CLIENT_SSL | CLIENT_COMPRESS) as u16;
        let mut greeting = sample_greeting(caps);
        let before = greeting_capabilities(&greeting).unwrap();
        assert_ne!(before & CLIENT_SSL, 0);
        strip_local_capabilities(&mut greeting);
        let after = greeting_capabilities(&greeting).unwrap();
        assert_eq!(after & CLIENT_SSL, 0);
        assert_eq!(after & CLIENT_COMPRESS, 0);
        assert_ne!(after & CLIENT_PROTOCOL_41, 0);
    }

    #[test]
    fn proxy_forwards_plain_client_over_upstream_ssl() {
        let cert_dir = std::path::Path::new("/tmp/cdk-mysql-proxy-certs");
        if !cert_dir.join("server-ca.pem").is_file() {
            eprintln!("skip: test certs missing");
            return;
        }
        let home = std::env::temp_dir().join("cdk-mysql-proxy-home");
        let _ = std::fs::create_dir_all(&home);
        std::env::set_var("HOME", &home);
        let config = MysqlProxyConfig {
            listen_host: "127.0.0.1".into(),
            listen_port: 13306,
            host: "127.0.0.1".into(),
            port: 13307,
            ssl_ca: cert_dir.join("server-ca.pem").display().to_string(),
            ssl_cert: cert_dir.join("client-cert.pem").display().to_string(),
            ssl_key: cert_dir.join("client-key.pem").display().to_string(),
            reject_unauthorized: true,
            upstream_ssl: true,
            iap_enabled: false,
            iap_vm: String::new(),
            iap_zone: String::new(),
            iap_project: String::new(),
            tunnel_local_port: 0,
        };
        start(None, config).expect("start proxy");
        std::thread::sleep(std::time::Duration::from_millis(300));
        let output = std::process::Command::new("node")
            .arg("/tmp/cdk-mysql-proxy-client.js")
            .output()
            .expect("run mysql2 client");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let _ = stop(None);
        std::thread::sleep(std::time::Duration::from_millis(200));
        for line in logs() {
            eprintln!("LOG {} {}", line.tone, line.text);
        }
        assert!(
            output.status.success() && stdout.contains("ok"),
            "plain client through proxy failed: {stdout} {stderr}"
        );
    }
}
