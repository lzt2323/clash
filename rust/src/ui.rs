mod view;

use crate::manager::Manager;
use crate::output::{active, clean, node_label, text, MODES};
use crate::storage::Cancellation;
use anyhow::{bail, Context, Result};
use crossterm::event::{self, Event, KeyCode as K, KeyEvent, KeyEventKind, KeyModifiers};
use serde_json::{json, Value};
use std::fs::File;
use std::io::{BufRead, BufReader, IsTerminal, Read, Seek, SeekFrom, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

const PAGES: [&str; 5] = ["节点", "模式", "订阅", "诊断", "设置与备份"];
pub struct Worker {
    pub action: String,
    process: Child,
    output: File,
    progress: Option<Receiver<(String, Value, usize)>>,
    total: usize,
    pub started: Instant,
    pub cancelled: bool,
    finished: bool,
}
impl Worker {
    fn start(manager: &Manager, action: &str, args: Vec<Value>) -> Result<Self> {
        let output = tempfile::tempfile()?;
        let executable = std::env::var_os("CLASH_WORKBENCH_WORKER")
            .map(std::path::PathBuf::from)
            .unwrap_or(std::env::current_exe()?);
        let measure = action == "delays_all";
        let mut process = Command::new(executable)
            .arg("--root")
            .arg(&manager.root)
            .arg("worker")
            .current_dir(&manager.root)
            .stdin(Stdio::piped())
            .stdout(output.try_clone()?)
            .stderr(if measure {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .spawn()
            .context("无法启动后台操作，请检查安装。")?;
        let progress = process.stderr.take().map(|pipe| {
            // Drain the pipe even while a dialog is open or the UI is waiting for cancellation.
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                    if let Ok(sample) = serde_json::from_str(&line) {
                        if tx.send(sample).is_err() {
                            break;
                        }
                    }
                }
            });
            rx
        });
        let mut request = json!({"action":action,"args":args});
        if measure {
            request["progress"] = json!(true);
        }
        let payload = serde_json::to_vec(&request)?;
        if payload.len() > 65535 {
            let _ = process.kill();
            let _ = process.wait();
            bail!("操作请求过长。")
        }
        let result = process
            .stdin
            .take()
            .context("后台输入不可用。")?
            .write_all(&[payload, b"\n".to_vec()].concat());
        if result.is_err() {
            let _ = process.kill();
            let _ = process.wait();
            bail!("后台操作未正常启动。")
        }
        Ok(Self {
            action: action.into(),
            process,
            output,
            progress,
            total: 0,
            started: Instant::now(),
            cancelled: false,
            finished: false,
        })
    }
    fn cancel(&mut self) {
        if !self.finished && !self.cancelled {
            self.cancelled = true;
            unsafe {
                libc::kill(self.process.id() as i32, libc::SIGINT);
            }
        }
    }
    fn poll(&mut self) -> Result<Option<Value>> {
        let Some(status) = self.process.try_wait()? else {
            return Ok(None);
        };
        self.finished = true;
        self.output.seek(SeekFrom::Start(0))?;
        let mut body = Vec::new();
        (&mut self.output)
            .take((crate::LIMIT + 1) as u64)
            .read_to_end(&mut body)?;
        let payload = serde_json::from_slice::<Value>(&body).ok();
        Ok(Some(match payload {
            Some(payload)
                if payload["ok"].is_boolean() && (payload["ok"] != true || status.success()) =>
            {
                payload
            }
            _ => json!({"ok":false,"error":"后台操作未正常完成，请运行诊断检查状态。"}),
        }))
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        if !self.finished {
            self.cancel();
            // A transaction in its commit phase must finish or roll back before exit.
            let _ = self.process.wait();
        }
    }
}

#[derive(Clone, Debug)]
enum Dialog {
    Confirm {
        title: String,
        body: String,
        action: String,
        args: Vec<Value>,
        yes: bool,
    },
    Form {
        kind: String,
        field: String,
        value: String,
        name: String,
        id: String,
        error: String,
    },
    Help,
}

pub struct Workbench {
    pub state: Value,
    pub page: usize,
    pub nav: bool,
    indices: [usize; 5],
    query: String,
    delays: serde_json::Map<String, Value>,
    diagnostics: Vec<String>,
    message: String,
    error: bool,
    dialog: Option<Dialog>,
    job: Option<Worker>,
    job_label: String,
    refresh: bool,
    diagnose: bool,
    quitting: bool,
    running: bool,
    rows: usize,
    too_small: bool,
}
impl Default for Workbench {
    fn default() -> Self {
        Self {
            state: json!({}),
            page: 0,
            nav: false,
            indices: [0; 5],
            query: String::new(),
            delays: Default::default(),
            diagnostics: vec!["进入诊断后可检查连接并恢复核心。".into()],
            message: "正在读取状态...".into(),
            error: false,
            dialog: None,
            job: None,
            job_label: String::new(),
            refresh: false,
            diagnose: false,
            quitting: false,
            running: true,
            rows: 1,
            too_small: false,
        }
    }
}
impl Workbench {
    fn notice(&mut self, message: impl Into<String>, error: bool) {
        self.message = message.into();
        self.error = error;
    }
    fn submit(&mut self, manager: &Manager, action: &str, args: Vec<Value>, label: &str) -> bool {
        if self.job.is_some() {
            self.notice("当前操作仍在进行，可继续浏览，请勿重复提交。", false);
            return false;
        }
        match Worker::start(manager, action, args) {
            Ok(job) => {
                if action == "delays_all" {
                    self.delays.clear();
                }
                self.job = Some(job);
                self.job_label = label.into();
                true
            }
            Err(_) => {
                self.notice("无法启动后台操作，请检查安装。", true);
                false
            }
        }
    }
    fn poll(&mut self, manager: &Manager) -> Result<()> {
        if let Some(job) = self.job.as_mut() {
            if let Some(progress) = &job.progress {
                for (name, delay, total) in progress.try_iter() {
                    job.total = total;
                    self.delays.insert(name, delay);
                }
            }
            if let Some(payload) = job.poll()? {
                let action = job.action.clone();
                self.job = None;
                if payload["ok"] != true {
                    self.notice(
                        if payload["cancelled"] == true {
                            "已取消当前操作。"
                        } else {
                            payload["error"].as_str().unwrap_or("操作失败，请重试。")
                        },
                        payload["cancelled"] != true,
                    );
                    if payload["cancelled"] == true {
                        self.refresh = false;
                        self.diagnose = false;
                    }
                    if action == "diagnose" {
                        self.diagnostics = vec![self.message.clone()];
                    }
                } else {
                    let result = &payload["result"];
                    match action.as_str() {
                        "status" => {
                            if !result.is_object() {
                                self.notice("状态返回格式异常，请重试。", true);
                            } else {
                                if self.state["active"] != result["active"] {
                                    self.delays.clear();
                                    self.indices[0] = 0;
                                }
                                self.state = result.clone();
                                if self.message == "正在读取状态..." {
                                    self.notice("", false);
                                }
                            }
                        }
                        "delays" | "delays_all" => {
                            if let Some(map) = result.as_object() {
                                self.delays.extend(map.clone());
                            }
                            self.notice("全部节点测速完成。", false);
                        }
                        "diagnose" => {
                            self.diagnostics = result
                                .as_array()
                                .map(|a| {
                                    a.iter()
                                        .filter_map(Value::as_str)
                                        .map(str::to_owned)
                                        .collect()
                                })
                                .unwrap_or_default();
                            self.notice("检测完成。", false);
                        }
                        _ => {
                            if ["use", "update", "edit", "backup_restore"]
                                .contains(&action.as_str())
                            {
                                self.delays.clear();
                            }
                            self.notice(result.as_str().unwrap_or("操作已完成。"), false);
                            self.refresh = true;
                        }
                    }
                }
                // A bulk update can commit earlier entries even if a later one fails.
                if action == "update_all" {
                    self.delays.clear();
                    self.refresh = true;
                }
                if self.quitting {
                    self.running = false;
                    return Ok(());
                }
            }
        }
        if self.job.is_none() {
            if self.refresh {
                self.refresh = false;
                self.submit(manager, "status", vec![], "刷新状态");
            } else if self.diagnose {
                self.diagnose = false;
                self.submit(manager, "diagnose", vec![], "检查连接");
            }
        }
        Ok(())
    }
    fn items(&self) -> Vec<Value> {
        match self.page {
            0 => {
                let Some(nodes) = active(&self.state).and_then(|s| s["nodes"].as_array()) else {
                    return vec![];
                };
                let query = self.query.to_lowercase();
                std::iter::once("AUTO")
                    .chain(nodes.iter().filter_map(Value::as_str).filter(|n| !matches!(*n, "AUTO" | "PROXY")))
                    .filter(|n| query.is_empty() || node_label(n).to_lowercase().contains(&query))
                    .map(Value::from).collect()
            }
            1=>MODES.iter().map(|(id,name,description)|json!({"id":id,"name":name,"description":description})).collect(),
            2=>self.state["subscriptions"].as_array().cloned().unwrap_or_default(),
            3=>vec![json!({"id":"diagnose","name":"重新检测"}),json!({"id":"restart","name":"重启核心"}),json!({"id":"stop","name":"停止核心"})],
            _=> {
                let settings = &self.state["maintenance"]["settings"];
                let seconds = settings["update_interval_secs"].as_u64().unwrap_or(0);
                let mut items = vec![
                    json!({"id":"auto_update","name":format!("订阅自动更新：{}", if seconds==0 {"关闭".into()}else{format!("每 {} 分钟",seconds/60)})}),
                    json!({"id":"update_all","name":"立即更新全部订阅"}),
                    json!({"id":"backup_create","name":"立即备份配置"}),
                    json!({"id":"backup_auto","name":format!("更新前自动备份：{}",if settings["backup_before_update"]==false {"关闭"}else{"开启"})}),
                    json!({"id":"backup_keep","name":format!("备份保留份数：{}",settings["backup_keep"].as_u64().unwrap_or(10))}),
                ];
                for name in self.state["maintenance"]["backups"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    items.push(json!({"id":format!("restore:{name}"),"name":format!("恢复：{name}")}));
                }
                items
            },
        }
    }
    fn selection(&self) -> Option<Value> {
        let items = self.items();
        items
            .get(self.indices[self.page].min(items.len().saturating_sub(1)))
            .cloned()
    }
    fn move_by(&mut self, amount: isize) {
        if self.nav {
            self.page = (self.page as isize + amount).rem_euclid(PAGES.len() as isize) as usize;
        } else {
            self.indices[self.page] = self.indices[self.page]
                .saturating_add_signed(amount)
                .min(self.items().len().saturating_sub(1));
        }
    }
    fn switch(&mut self, manager: &Manager, page: usize) {
        self.page = page;
        self.nav = false;
        if page == 3 {
            if self.job.is_some() {
                self.diagnose = true;
            } else {
                self.submit(manager, "diagnose", vec![], "检查连接");
            }
        }
    }
    fn confirm(&mut self, title: &str, body: &str, action: &str, args: Vec<Value>) {
        if self.job.is_some() {
            self.notice("当前操作仍在进行，请完成后再执行此操作。", false);
            return;
        }
        self.dialog = Some(Dialog::Confirm {
            title: title.into(),
            body: body.into(),
            action: action.into(),
            args,
            yes: false,
        });
    }
    fn stop_dialog(&mut self) {
        self.confirm(
            "停止核心",
            "会断开其他使用核心的终端。停止后请退出菜单并运行 clash off。",
            "stop",
            vec![],
        );
    }
    fn restart_dialog(&mut self) {
        self.confirm(
            "重启核心",
            "会中断正在使用核心的连接，也会影响其他终端。",
            "restart",
            vec![],
        );
    }
    fn form(&mut self, kind: &str, id: &str) {
        if self.job.is_some() {
            self.notice("当前操作仍在进行，请稍后再输入。", false);
            return;
        }
        self.dialog = Some(Dialog::Form {
            kind: kind.into(),
            field: if kind == "add" {
                "name"
            } else if kind == "auto_update" || kind == "backup_keep" {
                kind
            } else if kind == "search" {
                "search"
            } else {
                "url"
            }
            .into(),
            value: if kind == "search" {
                self.query.clone()
            } else {
                String::new()
            },
            name: String::new(),
            id: id.into(),
            error: String::new(),
        });
    }
    fn activate(&mut self, manager: &Manager) {
        if self.nav {
            self.switch(manager, self.page);
            return;
        }
        let Some(item) = self.selection() else {
            self.notice("请按 3 进入订阅管理，再按 a 添加订阅。", false);
            return;
        };
        match self.page {
            0 => {
                self.submit(manager, "select", vec![item], "选择节点");
            }
            1 => {
                self.submit(manager, "set_mode", vec![item["id"].clone()], "设置模式");
            }
            2 => {
                self.submit(manager, "use", vec![item["id"].clone()], "使用订阅");
            }
            4 => match text(&item, "id") {
                "auto_update" => self.form("auto_update", ""),
                "backup_keep" => self.form("backup_keep", ""),
                "backup_auto" => {
                    self.submit(
                        manager,
                        "backup_auto_set",
                        vec![json!(
                            if self.state["maintenance"]["settings"]["backup_before_update"]
                                == false
                            {
                                "on"
                            } else {
                                "off"
                            }
                        )],
                        "设置自动备份",
                    );
                }
                "update_all" | "backup_create" => {
                    self.submit(manager, text(&item, "id"), vec![], text(&item, "name"));
                }
                id if id.starts_with("restore:") => self.confirm(
                    "恢复配置",
                    "将替换当前订阅、节点和模式，并自动备份当前配置。",
                    "backup_restore",
                    vec![json!(&id[8..])],
                ),
                _ => {}
            },
            _ => match text(&item, "id") {
                "restart" => self.restart_dialog(),
                "stop" => self.stop_dialog(),
                _ => {
                    self.submit(manager, "diagnose", vec![], "检查连接");
                }
            },
        }
    }
    fn paste(&mut self, pasted: &str) {
        let Some(Dialog::Form {
            field,
            value,
            error,
            ..
        }) = &mut self.dialog
        else {
            return;
        };
        let pasted = pasted.trim();
        Self::append_input(field, value, error, pasted);
    }

    fn append_input(field: &str, value: &mut String, error: &mut String, input: &str) {
        let limit = if field == "url" {
            crate::MAX_INPUT
        } else {
            120
        };
        match crate::output::append_input(value, input, limit) {
            Ok(()) => error.clear(),
            Err(e) => *error = e.to_string(),
        }
    }
    fn dialog_key(&mut self, manager: &Manager, key: KeyEvent) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        if matches!(key.code, K::Esc) || ctrl(key, 'c') {
            self.notice("已取消输入。", false);
            return;
        }
        match &mut dialog {
            Dialog::Help => return,
            Dialog::Confirm {
                title,
                action,
                args,
                yes,
                ..
            } => match key.code {
                K::Tab | K::Left | K::Right | K::Char('h' | 'l') => *yes = !*yes,
                K::Char('y' | 'Y') => {
                    if self.submit(manager, action, args.clone(), title) {
                        return;
                    }
                }
                K::Enter if *yes => {
                    if self.submit(manager, action, args.clone(), title) {
                        return;
                    }
                }
                K::Enter | K::Char('n' | 'N') => {
                    self.notice("已取消操作。", false);
                    return;
                }
                _ => {}
            },
            Dialog::Form {
                kind,
                field,
                value,
                name,
                id,
                error,
            } => {
                if key.code == K::Enter {
                    let input = value.trim().to_owned();
                    if !error.is_empty() {
                        self.dialog = Some(dialog);
                        return;
                    }
                    if kind == "search" {
                        self.query = input;
                        self.indices[0] = 0;
                        return;
                    }
                    if kind == "auto_update" || kind == "backup_keep" {
                        if self.submit(
                            manager,
                            if kind == "auto_update" {
                                "auto_update_set"
                            } else {
                                "backup_keep"
                            },
                            vec![json!(input)],
                            "保存设置",
                        ) {
                            return;
                        }
                        self.dialog = Some(dialog);
                        return;
                    }
                    if field == "name" {
                        if input.is_empty() {
                            *error = "名称不能为空。".into();
                        } else if input.chars().count() > 60 {
                            *error = "名称最多 60 个字符。".into();
                        } else {
                            *name = input;
                            *field = "url".into();
                            value.clear();
                            error.clear();
                        }
                    } else if input.is_empty() {
                        *error = "订阅地址不能为空。".into();
                    } else {
                        let action = if kind == "add" { "add" } else { "edit" };
                        let args =
                            vec![json!(if action == "add" { name } else { id }), json!(input)];
                        if self.submit(
                            manager,
                            action,
                            args,
                            if action == "add" {
                                "添加订阅"
                            } else {
                                "更新地址"
                            },
                        ) {
                            return;
                        }
                    }
                } else if key.code == K::Backspace {
                    value.pop();
                    error.clear();
                } else if ctrl(key, 'u') {
                    value.clear();
                    error.clear();
                } else if let K::Char(c) = key.code {
                    if !key.modifiers.contains(KeyModifiers::CONTROL) && !c.is_control() {
                        Self::append_input(field, value, error, c.encode_utf8(&mut [0; 4]));
                    }
                }
            }
        }
        self.dialog = Some(dialog);
    }
    pub fn key(&mut self, manager: &Manager, key: KeyEvent) {
        // Crossterm reports Esc followed immediately by a character as Alt+key.
        // Preserve the MVP's Esc-cancel followed by normal navigation behavior.
        if key.modifiers.contains(KeyModifiers::ALT) && matches!(key.code, K::Char(_)) {
            let mut plain = key;
            plain.modifiers.remove(KeyModifiers::ALT);
            self.key(manager, KeyEvent::new(K::Esc, KeyModifiers::NONE));
            self.key(manager, plain);
            return;
        }
        if self.too_small {
            if matches!(key.code, K::Char('q' | 'Q')) || ctrl(key, 'd') || ctrl(key, 'c') {
                self.quit();
            }
            return;
        }
        if ctrl(key, 'd') {
            self.dialog = None;
            self.quit();
            return;
        }
        if self.dialog.is_some() {
            self.dialog_key(manager, key);
            return;
        }
        if ctrl(key, 'c') || key.code == K::Esc {
            self.nav = true;
            if let Some(job) = self.job.as_mut() {
                job.cancel();
                self.notice("正在取消，等待当前操作结束；可继续浏览。", false);
            } else {
                self.notice("已返回任务导航。", false);
            }
            return;
        }
        if !self.error
            && matches!(
                key.code,
                K::Up
                    | K::Down
                    | K::Home
                    | K::End
                    | K::PageUp
                    | K::PageDown
                    | K::Char('j' | 'k' | 'n' | 'p' | 'g')
            )
        {
            self.message.clear();
        }
        match key.code {
            K::Char('q' | 'Q') => self.quit(),
            K::Char(c @ '1'..='5') => self.switch(manager, (c as u8 - b'1') as usize),
            K::Left => self.nav = true,
            K::Right if self.nav => self.switch(manager, self.page),
            K::Tab => {
                if self.nav {
                    self.switch(manager, self.page);
                } else {
                    self.nav = true;
                }
            }
            K::Up | K::Char('k') => self.move_by(-1),
            K::Down | K::Char('j') => self.move_by(1),
            K::PageDown | K::Char('n') if !self.nav => self.move_by(self.rows as isize),
            K::PageUp | K::Char('p') if !self.nav => self.move_by(-(self.rows as isize)),
            K::Home | K::Char('g') if !self.nav => self.indices[self.page] = 0,
            K::End if !self.nav => self.indices[self.page] = self.items().len().saturating_sub(1),
            K::Enter => self.activate(manager),
            K::Char('/') if self.page == 0 => self.form("search", ""),
            K::Char('t') if self.page == 0 && active(&self.state).is_some() => {
                self.submit(manager, "delays_all", vec![], "全部节点测速");
            }
            K::Char('s') => {
                self.submit(manager, "ensure", vec![], "启动核心");
            }
            K::Char('x') => self.stop_dialog(),
            K::Char('r') => {
                let action = if self.page == 3 { "diagnose" } else { "status" };
                self.submit(
                    manager,
                    action,
                    vec![],
                    if self.page == 3 {
                        "检查连接"
                    } else {
                        "刷新状态"
                    },
                );
            }
            K::Char('R') if self.page == 3 => self.restart_dialog(),
            K::Char('a') if self.page == 2 => self.form("add", ""),
            K::Char(c @ ('u' | 'e' | 'd')) if self.page == 2 => {
                if let Some(item) = self.selection() {
                    match c {
                        'u' => {
                            self.submit(manager, "update", vec![item["id"].clone()], "更新订阅");
                        }
                        'e' => self.form("edit", text(&item, "id")),
                        _ => {
                            let impact = if item["id"] != self.state["active"] {
                                "将移除此订阅记录。"
                            } else if self.state["subscriptions"]
                                .as_array()
                                .is_some_and(|s| s.len() == 1)
                            {
                                "这是最后一个订阅。\n删除后核心将停止。\n请运行 clash off 清理终端代理。"
                            } else {
                                "将切换到其他订阅。"
                            };
                            // The title may be truncated. Keep consequences in the body.
                            self.confirm(
                                &format!("删除订阅  {}", clean(text(&item, "name"))),
                                impact,
                                "remove",
                                vec![item["id"].clone()],
                            );
                        }
                    }
                }
            }
            K::Char('?') => self.dialog = Some(Dialog::Help),
            _ => {}
        }
    }
    fn quit(&mut self) {
        if let Some(job) = self.job.as_mut() {
            job.cancel();
            self.quitting = true;
            self.notice("正在取消，等待当前操作结束后退出。", false);
        } else {
            self.running = false;
        }
    }
}

fn ctrl(key: KeyEvent, c: char) -> bool {
    key.code == K::Char(c) && key.modifiers.contains(KeyModifiers::CONTROL)
}

// Crossterm 0.28 can loop inside read() when SSH closes a PTY. Keep the
// main thread able to release its operation lock and finish any transaction.
fn terminal_events() -> std::io::Result<Receiver<Event>> {
    let (tx, rx) = mpsc::sync_channel(16);
    std::thread::Builder::new().spawn(move || {
        while let Ok(event) = event::read() {
            if tx.send(event).is_err() {
                break;
            }
        }
    })?;
    Ok(rx)
}

fn disconnected() -> bool {
    // A PTY can still pass isatty() after the SSH client has closed its end.
    let mut stdin = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: poll receives exactly one live descriptor and never blocks.
    let ready = unsafe { libc::poll(&mut stdin, 1, 0) };
    ready > 0 && stdin.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
}

pub fn run(manager: &Manager) -> Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        bail!("菜单需要交互终端；查看状态请运行 clash status。")
    }
    let closed = Cancellation::default();
    closed.install()?;
    let mut terminal = ratatui::try_init()
        .context("当前终端无法打开工作台，请检查 TERM 或使用 clash menu --plain。")?;
    let result = (|| -> Result<()> {
        crossterm::execute!(std::io::stdout(), event::EnableBracketedPaste)?;
        let input = terminal_events()?;
        let mut app = Workbench::default();
        app.submit(manager, "status", vec![], "读取状态");
        let mut redraw = true;
        while app.running {
            let busy = app.job.is_some();
            app.poll(manager)?;
            if !app.running || closed.0.load(Ordering::Relaxed) || disconnected() {
                break;
            }
            if redraw || busy || app.job.is_some() {
                terminal.draw(|frame| app.render(frame))?;
            }
            redraw = true;
            match input.recv_timeout(Duration::from_millis(80)) {
                Ok(Event::Key(key)) if key.kind != KeyEventKind::Release => app.key(manager, key),
                Ok(Event::Paste(value)) if !app.too_small => app.paste(&value),
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => redraw = false,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        Ok(())
    })();
    if disconnected() {
        // Ratatui 0.29 Drop tries to restore the cursor and prints any error to
        // the same dead PTY, which panics. The command exits immediately here.
        std::mem::forget(terminal);
        return result;
    }
    let disabled = crossterm::execute!(std::io::stdout(), event::DisableBracketedPaste);
    ratatui::restore();
    result?;
    Ok(disabled?)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Workbench {
        Workbench {
            state: json!({"active":"a","node":"AUTO","mode":"rule","name":"主订阅","shell_proxy":"未开启","subscriptions":[{"id":"a","name":"主订阅","nodes":["香港 01","Tokyo 02"]}]}),
            ..Default::default()
        }
    }
    #[test]
    fn navigation_previews_without_starting_work() {
        let mut app = fixture();
        app.nav = true;
        app.move_by(2);
        assert_eq!(app.page, 2);
        assert!(app.nav);
        assert!(app.job.is_none());
        app.move_by(2);
        assert_eq!(app.page, 4);
    }
    #[test]
    fn search_and_selection_are_bounded() {
        let mut app = fixture();
        app.query = "tokyo".into();
        assert_eq!(app.items(), vec![json!("Tokyo 02")]);
        app.move_by(100);
        assert_eq!(app.selection(), Some(json!("Tokyo 02")));
    }
    #[test]
    fn destructive_confirmation_defaults_to_cancel() {
        let mut app = fixture();
        app.stop_dialog();
        assert!(matches!(
            app.dialog,
            Some(Dialog::Confirm { yes: false, .. })
        ));
    }
    #[test]
    fn node_grid_keeps_one_cursor_and_long_names_away_from_latency() {
        let mut app = fixture();
        app.message.clear();
        let name = "🇭🇰 香港 - 非常长的节点名称 01".repeat(4);
        let mut nodes = vec![name.clone()];
        nodes.extend((2..=120).map(|n| format!("节点-{n}")));
        app.state["subscriptions"][0]["nodes"] = json!(nodes);
        app.delays.insert(name, json!(123));
        for (w, h) in [
            (30, 12),
            (40, 15),
            (80, 24),
            (95, 17),
            (96, 18),
            (117, 20),
            (118, 20),
            (182, 38),
            (240, 30),
        ] {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
            for i in [1, 53, 120] {
                app.indices[0] = i;
                terminal.draw(|f| app.render(f)).unwrap();
                let buffer = terminal.backend().buffer();
                let mut selected = Vec::new();
                for y in 0..h - 2 {
                    let mut x = 0;
                    let mut line = String::new();
                    while x < w {
                        let symbol = buffer[(x, y)].symbol();
                        line.push_str(symbol);
                        // Continuation cells of wide glyphs are not emitted by the terminal.
                        x += unicode_width::UnicodeWidthStr::width(symbol).max(1) as u16;
                    }
                    if line.contains('>') {
                        selected.push(line);
                    }
                }
                assert_eq!(selected.len(), 1, "{w}x{h}");
                let expected = if i == 1 {
                    "123 ms".to_string()
                } else {
                    format!("节点-{i}")
                };
                assert!(selected[0].contains(&expected), "{w}x{h}: {selected:?}");
            }
        }
    }
    #[test]
    fn renders_wide_narrow_and_small_terminals_without_panics() {
        for (width, height) in [
            (220, 50),
            (182, 38),
            (130, 20),
            (120, 30),
            (96, 18),
            (95, 18),
            (80, 24),
            (56, 17),
            (45, 15),
            (40, 24),
            (30, 12),
            (29, 12),
            (30, 11),
            (10, 5),
        ] {
            let backend = ratatui::backend::TestBackend::new(width, height);
            let mut terminal = ratatui::Terminal::new(backend).unwrap();
            let mut app = fixture();
            for page in 0..PAGES.len() {
                app.page = page;
                terminal.draw(|f| app.render(f)).unwrap();
            }
            app.form("add", "");
            if let Some(Dialog::Form { field, value, .. }) = &mut app.dialog {
                *field = "url".into();
                *value = "https://host/?token=PRIVATE".into();
            }
            terminal.draw(|f| app.render(f)).unwrap();
            let output = format!("{:?}", terminal.backend().buffer());
            assert!(!output.contains("PRIVATE"));
        }
    }
}
