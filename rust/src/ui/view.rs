//! Terminal layout in character cells. Navigation and commands live in the parent module.
use super::{Dialog, Workbench, PAGES};
use crate::output::{active, clean, clip, delay_label, mode_label, node_label, text};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};
use ratatui::Frame;
use serde_json::Value;
use unicode_width::UnicodeWidthStr;

struct Theme {
    base: Style,
    panel: Style,
    muted: Style,
    accent: Style,
    key: Style,
    good: Style,
    error: Style,
    selected: Style,
    tab: Style,
}

impl Theme {
    fn new() -> Self {
        let color = std::env::var_os("NO_COLOR").is_none();
        let rgb = matches!(
            std::env::var("COLORTERM").as_deref(),
            Ok("truecolor" | "24bit")
        );
        let tone = |index, r, g, b| {
            if rgb {
                Color::Rgb(r, g, b)
            } else {
                Color::Indexed(index)
            }
        };
        let plain = Style::default();
        let fg = |c| if color { plain.fg(c) } else { plain };
        let ink = tone(234, 16, 27, 36);
        let mint = tone(116, 125, 211, 212);
        let inverse = plain.add_modifier(Modifier::REVERSED);
        Self {
            base: if color {
                plain.bg(ink).fg(tone(255, 242, 244, 237))
            } else {
                plain
            },
            panel: if color {
                plain.bg(tone(235, 25, 42, 54))
            } else {
                plain
            },
            muted: fg(tone(248, 161, 182, 196)),
            accent: fg(mint).add_modifier(Modifier::BOLD),
            key: fg(tone(222, 239, 189, 112)).add_modifier(Modifier::BOLD),
            good: fg(tone(114, 132, 222, 171)),
            error: fg(tone(210, 255, 149, 145)).add_modifier(Modifier::BOLD),
            selected: if color {
                plain.bg(tone(23, 30, 83, 93)).fg(Color::White)
            } else {
                inverse
            },
            tab: if color {
                plain.bg(mint).fg(ink)
            } else {
                inverse
            }
            .add_modifier(Modifier::BOLD),
        }
    }
}

fn fill(frame: &mut Frame, rect: Rect, style: Style) {
    frame.buffer_mut().set_style(rect, style);
}

fn put(frame: &mut Frame, x: u16, y: u16, value: &str, width: u16, style: Style) {
    if x < frame.area().width && y < frame.area().height {
        frame
            .buffer_mut()
            .set_string(x, y, clip(value, width as usize), style);
    }
}

fn paragraph(frame: &mut Frame, area: Rect, value: &str, style: Style) {
    let lines = value.split('\n').map(clean).collect::<Vec<_>>().join("\n");
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .style(style),
        area,
    );
}

impl Workbench {
    pub(super) fn render(&mut self, frame: &mut Frame) {
        let theme = Theme::new();
        let area = frame.area();
        let (w, h) = (area.width, area.height);
        fill(frame, area, theme.base);
        self.too_small = w < 30 || h < 12;
        if self.too_small {
            put(frame, 0, 0, "CLASH   q 退出", w, theme.accent);
            paragraph(
                frame,
                Rect::new(0, 1, w, h.saturating_sub(1)),
                "请扩大至 30 列 × 12 行",
                theme.muted,
            );
            return;
        }
        let sidebar = w >= 96 && h >= 18;
        self.header(frame, &theme);
        let (x, y) = if sidebar {
            self.sidebar(frame, &theme);
            (24, 2)
        } else {
            self.tabs(frame, &theme);
            (1, 3)
        };
        let bottom = self.footer(frame, x, &theme);
        let body = Rect::new(x, y, w - x - if sidebar { 2 } else { 1 }, bottom - y);
        self.list(frame, body, &theme);
        if let Some(dialog) = &self.dialog {
            render_dialog(frame, dialog, &theme);
        }
    }

    fn header(&self, frame: &mut Frame, theme: &Theme) {
        let w = frame.area().width;
        fill(frame, Rect::new(0, 0, w, 1), theme.panel);
        put(frame, 1, 0, " CLASH ", 7, theme.tab);
        if w >= 56 {
            put(frame, 9, 0, "Linux", 5, theme.accent);
        }
        let shell = text(&self.state, "shell_proxy");
        let core = self.state["running"] == true;
        let proxy = match (shell, w) {
            ("", _) => "读取中",
            ("已设置，但核心未就绪", 30..=52) => "未就绪",
            ("部分设置或其他代理", 30..=52) => "其他",
            _ => shell,
        };
        let label = if w >= 45 { "终端代理 " } else { "代理 " };
        let proxy = clip(proxy, (w - 24) as usize);
        let x = w - 1 - proxy.width() as u16;
        put(
            frame,
            x,
            0,
            &proxy,
            w - x,
            if shell == "已开启" {
                theme.good
            } else {
                theme.key
            },
        );
        let x = x - label.width() as u16;
        put(frame, x, 0, label, w - x, theme.muted);
        let x = x - if w >= 45 { 14 } else { 10 };
        put(frame, x.max(8), 0, "核心", 4, theme.muted);
        put(
            frame,
            x + 5,
            0,
            if core {
                "就绪"
            } else if w < 45 {
                "异常"
            } else {
                "未就绪"
            },
            6,
            if core { theme.good } else { theme.error },
        );
    }

    fn sidebar(&self, frame: &mut Frame, theme: &Theme) {
        let h = frame.area().height;
        fill(frame, Rect::new(0, 1, 22, h - 2), theme.panel);
        put(
            frame,
            2,
            2,
            if self.nav {
                "导航 / 预览"
            } else {
                "导航"
            },
            18,
            theme.muted,
        );
        let step = if h >= 25 { 2 } else { 1 };
        for (i, name) in PAGES.iter().enumerate() {
            let y = 4 + i as u16 * step;
            let mark = if self.page == i && self.nav { ">" } else { " " };
            let style = if self.page == i {
                theme.tab
            } else {
                Style::default()
            };
            fill(frame, Rect::new(1, y, 20, 1), style);
            put(
                frame,
                1,
                y,
                &format!("{mark} {}   {name}", i + 1),
                20,
                style,
            );
        }
        for (i, (label, value)) in self.summary().iter().enumerate() {
            let y = h - 8 + i as u16 * 2;
            put(frame, 2, y, label, 18, theme.muted);
            put(frame, 2, y + 1, value, 18, theme.accent);
        }
    }

    fn summary(&self) -> [(&str, String); 3] {
        [
            ("当前订阅", text(&self.state, "name").into()),
            ("代理模式", mode_label(text(&self.state, "mode")).into()),
            (
                "使用中",
                if active(&self.state).is_some() {
                    node_label(text(&self.state, "node"))
                } else {
                    "无节点".into()
                },
            ),
        ]
    }

    fn tabs(&self, frame: &mut Frame, theme: &Theme) {
        let w = frame.area().width;
        let [(_, sub), (_, mode), (_, node)] = self.summary();
        let split = (w - 8) / 2;
        put(frame, 1, 1, &sub, split - 1, theme.accent);
        put(frame, split + 1, 1, &mode, 4, theme.muted);
        put(
            frame,
            split + 7,
            1,
            &format!("* {node}"),
            w - split - 8,
            theme.good,
        );
        fill(frame, Rect::new(0, 2, w, 1), theme.panel);
        for (i, name) in PAGES.iter().enumerate() {
            let x = w / 5 * i as u16;
            let width = w / 5;
            let name = if i == 4 && width < 14 { "设置" } else { name };
            let label = if width < 8 {
                format!("{}{name}", i + 1)
            } else {
                format!("{} {name}", i + 1)
            };
            let style = if self.page == i {
                theme.tab
            } else {
                Style::default()
            };
            fill(frame, Rect::new(x, 2, width, 1), style);
            put(
                frame,
                x + (width - label.width() as u16) / 2,
                2,
                &label,
                width,
                style,
            );
        }
    }

    fn list(&mut self, frame: &mut Frame, mut area: Rect, theme: &Theme) {
        let items = self.items();
        let len = items.len();
        let index = self.indices[self.page].min(len.saturating_sub(1));
        self.indices[self.page] = index;
        let details = match (self.page, items.get(index)) {
            (1, Some(mode)) => text(mode, "description").to_owned(),
            (2, Some(sub)) => format!(
                "{} 个节点    更新于 {}",
                sub["nodes"].as_array().map_or(0, Vec::len),
                text(sub, "updated")
            ),
            (3, _) => self.diagnostics.join("\n"),
            (4, _) => format!(
                "最近更新    {}",
                self.state["maintenance"]["last_run"]["message"]
                    .as_str()
                    .unwrap_or("暂无记录")
            ),
            _ => String::new(),
        };
        if !details.is_empty() {
            let lines = if self.page == 3 { 6 } else { 2 };
            let n = lines.min(area.height.saturating_sub(4));
            area.height -= n;
            paragraph(
                frame,
                Rect::new(area.x, area.bottom(), area.width, n),
                &details,
                theme.muted,
            );
        }
        let gap = u16::from(area.height >= 15);
        let height = (area.height - 1 - gap) as usize;
        // Keep the order vertical so arrow keys and page jumps follow the same list.
        let columns = if self.page == 0 {
            len.div_ceil(height)
                .min((area.width / 46) as usize)
                .clamp(1, 3)
        } else {
            1
        };
        self.rows = height * columns;
        let offset = index / self.rows * self.rows;
        let count = (len - offset).min(self.rows);
        let stride = count.div_ceil(columns).max(1);
        let width = (area.width + 2) / columns as u16 - 2;
        let group_rows = self.page == 0 && stride + (stride - 1) / 5 <= height;
        let heading = if self.page == 0 && !self.query.is_empty() {
            format!("搜索  {}", self.query)
        } else {
            PAGES[self.page].into()
        };
        for col in 0..columns {
            let x = area.x + (width + 2) * col as u16;
            let start = col * stride;
            let end = (start + stride).min(count);
            if len == 0 {
                put(frame, x, area.y, &heading, width, theme.accent);
                let message = if self.page == 0 && active(&self.state).is_some() {
                    "没有匹配的节点，按 / 修改搜索。"
                } else if self.page == 2 {
                    "按 a 添加第一个订阅。"
                } else {
                    "按 3 进入订阅，再按 a 添加。"
                };
                paragraph(
                    frame,
                    Rect::new(x, area.y + 2, width, area.height - 2),
                    message,
                    theme.muted,
                );
                return;
            }
            if start >= end {
                break;
            }
            let mut range = if len > count || columns > 1 {
                format!("{}-{} / {len}", offset + start + 1, offset + end)
            } else {
                format!("{len} 项")
            };
            if range.width() + 16 > width as usize {
                range = format!("{} / {len}", index + 1);
            }
            let right = if self.page == 0 { "延迟" } else { "" };
            let end_x = x + width - 1;
            let range_x = end_x - right.width() as u16 - range.width() as u16 - 2;
            put(
                frame,
                x + 1,
                area.y,
                &heading,
                range_x.saturating_sub(x + 2),
                theme.accent,
            );
            put(
                frame,
                range_x,
                area.y,
                &range,
                range.width() as u16,
                theme.muted,
            );
            put(
                frame,
                end_x - right.width() as u16,
                area.y,
                right,
                4,
                theme.muted,
            );
            for pos in start..end {
                let i = offset + pos;
                let row = (pos - start) as u16;
                let y = area.y + 1 + gap + row + if group_rows { row / 5 } else { 0 };
                if let Some(label) = self.row(frame, Rect::new(x, y, width, 1), theme, &items[i], i)
                {
                    let detail = Rect::new(area.x, frame.area().height - 2, area.width, 1);
                    frame.render_widget(Clear, detail);
                    fill(frame, detail, theme.base);
                    // The list already shows the prefix. Keep the distinguishing suffix visible.
                    let line = Line::styled(clean(&label), theme.muted);
                    if line.width() > detail.width as usize {
                        put(frame, detail.x, detail.y, "...", 3, theme.muted);
                        frame.render_widget(
                            line.right_aligned(),
                            Rect::new(detail.x + 3, detail.y, detail.width - 3, 1),
                        );
                    } else {
                        frame.render_widget(line, detail);
                    }
                }
            }
        }
    }

    fn row(
        &self,
        frame: &mut Frame,
        rect: Rect,
        theme: &Theme,
        item: &Value,
        i: usize,
    ) -> Option<String> {
        let current = match self.page {
            0 => *item == self.state["node"],
            1 => item["id"] == self.state["mode"],
            2 => item["id"] == self.state["active"],
            _ => false,
        };
        let focused = !self.nav && i == self.indices[self.page];
        let style = if focused {
            theme.selected
        } else if current {
            theme.good
        } else {
            Style::default()
        };
        let (x, y) = (rect.x, rect.y);
        fill(frame, rect, style);
        if focused {
            put(frame, x, y, ">", 1, style.add_modifier(Modifier::BOLD));
        }
        let mut left = x + 2;
        let mut right = rect.right() - 1;
        let label = if self.page == 0 {
            let node = item.as_str().unwrap_or_default();
            let delay = self.delays.get(node);
            let (label, tint) = match delay {
                None => ("–".to_owned(), theme.muted),
                Some(v) if v.as_u64().is_some_and(|d| d > 0 && d < 150) => {
                    (delay_label(delay), theme.good)
                }
                Some(v) if v.as_u64().is_some_and(|d| d >= 150) => (delay_label(delay), theme.key),
                _ => (delay_label(delay), theme.error),
            };
            let size = (label.width().min(11)) as u16;
            right -= size;
            put(
                frame,
                right,
                y,
                &label,
                size,
                if focused { style } else { tint },
            );
            if rect.width >= 38 {
                let number = format!("{:02}", i + 1);
                put(
                    frame,
                    left,
                    y,
                    &number,
                    number.len() as u16,
                    if focused { style } else { theme.muted },
                );
                left += number.len() as u16 + 1;
            }
            node_label(node)
        } else {
            text(item, "name").to_owned()
        };
        if current {
            put(
                frame,
                left,
                y,
                "*",
                1,
                theme.good.add_modifier(Modifier::BOLD),
            );
        }
        let available = right - left - 3;
        put(frame, left + 2, y, &label, available, style);
        (focused
            && label.width() > available as usize
            && self.job.is_none()
            && self.message.is_empty())
        .then_some(label)
    }

    fn footer(&self, frame: &mut Frame, start: u16, theme: &Theme) -> u16 {
        let (w, h) = (frame.area().width, frame.area().height);
        let y = h - 1;
        fill(frame, Rect::new(0, y, w, 1), theme.panel);
        let actions: &[(&str, &str)] = if self.nav {
            &[("↑↓", "预览"), ("Enter", "进入")]
        } else {
            match self.page {
                0 => &[("Enter", "使用"), ("/", "搜索"), ("t", "全测")],
                1 => &[("Enter", "应用")],
                2 => &[
                    ("a", "添加"),
                    ("Enter", "使用"),
                    ("u", "更新"),
                    ("e", "编辑"),
                    ("d", "删除"),
                ],
                3 => &[("r", "检测"), ("R", "重启"), ("Enter", "执行")],
                _ => &[("Enter", "执行"), ("r", "刷新")],
            }
        };
        let mut x = 1;
        let end = if w >= 40 { w - 14 } else { w - 7 };
        for &(key, name) in actions.iter().chain(&[
            ("↑↓", "浏览"),
            ("Tab", "切换"),
            ("n/p", "翻页"),
            ("s", "启动"),
            ("x", "停止"),
        ]) {
            if self.nav && key == "↑↓" && name == "浏览" {
                continue;
            }
            let kw = key.width() as u16;
            let nw = name.width() as u16;
            if x + kw + nw + 1 > end {
                break;
            }
            put(frame, x, y, key, kw, theme.key);
            put(frame, x + kw + 1, y, name, nw, Style::default());
            x += kw + nw + if w >= 90 { 4 } else { 3 };
        }
        if w >= 40 {
            put(frame, w - 14, y, "? 帮助", 6, theme.muted);
        }
        put(frame, w - 7, y, "q 退出", 6, theme.muted);
        let width = w - start - 1;
        let mut msg = self.message.clone();
        let mut style = if self.error { theme.error } else { theme.muted };
        if let Some(job) = &self.job {
            style = theme.key;
            if job.cancelled {
                msg = "正在取消，等待安全结束。".into();
            } else {
                let count = if job.total > 0 {
                    format!("  {}/{}", self.delays.len(), job.total)
                } else {
                    String::new()
                };
                let label = if w < 48 && job.action == "delays_all" {
                    "测速"
                } else {
                    &self.job_label
                };
                msg = format!(
                    "{label}{count}  {}s  Esc 取消",
                    job.started.elapsed().as_secs()
                );
                if job.total > 0 && width >= 72 {
                    let x = start + width - 24;
                    let completed = (self.delays.len().min(job.total) * 24 / job.total) as u16;
                    fill(frame, Rect::new(x, y - 1, 24, 1), theme.panel);
                    fill(frame, Rect::new(x, y - 1, completed, 1), theme.tab);
                }
            }
        } else if msg.is_empty() && self.page == 0 && !self.nav {
            msg = "* 使用中    > 当前光标".into();
        }
        let lines = if self.job.is_none() && self.error && msg.width() > width as usize {
            2
        } else {
            1
        };
        if lines == 2 {
            paragraph(
                frame,
                Rect::new(start, y - lines, width, lines),
                &msg,
                style,
            );
        } else {
            put(frame, start, y - 1, &msg, width, style);
        }
        y - lines
    }
}

fn render_dialog(frame: &mut Frame, dialog: &Dialog, theme: &Theme) {
    let accent = theme.accent;
    let reverse = theme.tab;
    let area = frame.area();
    let width = 58.min(area.width - 2);
    let height = if matches!(dialog, Dialog::Help) {
        13
    } else {
        10
    }
    .min(area.height - 2);
    let rect = Rect::new(
        (area.width - width) / 2,
        (area.height - height) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, rect);
    frame.render_widget(
        Block::bordered()
            .border_type(ratatui::widgets::BorderType::Rounded)
            .style(theme.base.patch(theme.panel))
            .border_style(theme.accent),
        rect,
    );
    let x = rect.x + 2;
    let y = rect.y;
    let inner = width - 4;
    match dialog {
        Dialog::Help => {
            put(frame, x, y + 1, "帮助", inner, accent);
            let help="1-5 任务   Tab 切换区域\n↑↓/jk 浏览   Enter 执行\nn/p 翻页  / 搜索  t 测速\na 添加  u 更新  e 改地址\nd 删除  s 启动  x 停止\n* 使用中   > 光标\nEsc 取消   q 退出工作台\nr 刷新   诊断页 R 重启\n返回终端用 clash on 开启代理";
            paragraph(
                frame,
                Rect::new(x, y + 2, inner, height - 3),
                help,
                Style::default(),
            );
        }
        Dialog::Confirm {
            title, body, yes, ..
        } => {
            put(frame, x, y + 1, title, inner, accent);
            paragraph(
                frame,
                Rect::new(x, y + 3, inner, height - 6),
                body,
                Style::default(),
            );
            put(
                frame,
                x,
                y + height - 3,
                "[取消]",
                10,
                if !yes { reverse } else { Style::default() },
            );
            put(
                frame,
                x + 10,
                y + height - 3,
                "[确认]",
                inner - 10,
                if *yes { reverse } else { Style::default() },
            );
            put(
                frame,
                x,
                y + height - 2,
                "Tab 切换  Enter 执行",
                inner,
                Style::default(),
            );
        }
        Dialog::Form {
            kind,
            field,
            value,
            error,
            ..
        } => {
            put(
                frame,
                x,
                y + 1,
                if kind == "add" {
                    "添加订阅"
                } else if kind == "edit" {
                    "编辑订阅地址"
                } else if kind == "auto_update" {
                    "自动更新间隔"
                } else if kind == "backup_keep" {
                    "备份保留份数"
                } else {
                    "搜索节点"
                },
                inner,
                accent,
            );
            put(
                frame,
                x,
                y + 3,
                if field == "auto_update" {
                    "输入 30m / 6h / 1d，off 关闭"
                } else if field == "backup_keep" {
                    "输入保留份数：1–100"
                } else if field == "name" {
                    "订阅名称"
                } else if field == "url" {
                    "订阅地址（隐藏）"
                } else {
                    "搜索词（留空显示全部）"
                },
                inner,
                Style::default(),
            );
            let mut displayed = if field == "url" {
                "*".repeat(value.chars().count().min((inner - 2) as usize))
            } else {
                clean(value)
            };
            while displayed.width() > (inner - 2) as usize {
                displayed.remove(0);
            }
            put(frame, x, y + 4, &format!("> {displayed}"), inner, reverse);
            put(frame, x, y + 6, error, inner, theme.error);
            put(
                frame,
                x,
                y + height - 2,
                "Enter 继续  Esc 取消  ^U 清空",
                inner,
                Style::default(),
            );
        }
    }
}
