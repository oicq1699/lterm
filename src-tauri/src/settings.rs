//! 界面偏好设置，与服务器列表同目录持久化（data/settings.json）。
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, State};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub font_family: String,
    pub font_size: u32,
    /// 远程文件浏览器文本预览/编辑字号（px）
    pub file_font_size: u32,
    /// 远程文件浏览器文本预览/编辑字体，空串=默认等宽字体
    pub file_font_family: String,
    pub copy_on_select: bool,
    pub confirm_multi_line: bool,
    pub aside_hidden: bool,
    /// 右键弹出菜单（复制/粘贴/克隆）；关闭则维持"右键=复制选区否则粘贴"
    pub context_menu: bool,
    /// 收起的分组文件夹名（空串 = 未分组）
    pub collapsed_folders: Vec<String>,
    /// Ctrl+Enter 发送什么：newline=等价 Alt+Enter（多数 TUI 的换行键）/ csiu=Kitty 编码 / same=不拦截（原样 Enter）
    pub ctrl_enter: String,
    /// Shift+Enter 是否按 ctrl_enter 的偏好一起改写（终端里二者默认都和 Enter 同字节）
    pub shift_enter: bool,
    /// ANSI 调色板名，见前端 lib/termPalette.ts；未知名字前端会回落到 tango
    pub palette: String,
    /// 增亮档位 0=关 1..3，直接把配色表数值做伽马提升
    pub bright: u32,
    /// 关闭仍在线的会话标签前弹确认
    pub confirm_close: bool,
    /// 服务器列表紧凑模式：一行只显示标题，操作走右键菜单
    pub compact_list: bool,
    /// SFTP 路径框历史目录的下拉条数
    pub sftp_hist: u32,
    /// SFTP 面板删除文件/目录前弹确认
    pub confirm_sftp_delete: bool,
    /// SFTP 传输遇到同名文件时弹确认；关掉就是原来的静默覆盖
    pub confirm_sftp_overwrite: bool,
    /// 启动时静默检查一次新版本（GitHub Releases）
    pub check_update: bool,
    /// 被「忽略此版本」跳过的版本号，空串 = 没跳过任何版本
    pub skip_update: String,
    /// 编辑远端文件使用的外部编辑器命令，空串 = 用系统默认关联程序
    pub edit_cmd: String,
    /// SFTP 打开方式：embedded=标签内嵌面板，window=独立窗口
    pub sftp_window: String,
    /// 反转复制/粘贴快捷键：Ctrl+C/V 复制粘贴，Ctrl+Shift+C/V 发原始 \x03/\x16
    pub swap_copy_paste: bool,
    /// 软件渲染：不加载 WebGL 插件，走 xterm 自带的 DOM 渲染器（Windows GPU 花屏/丢字时救急）
    pub software_render: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            font_family: String::new(),
            font_size: 14,
            file_font_size: 13,
            file_font_family: String::new(),
            copy_on_select: true,
            confirm_multi_line: true,
            aside_hidden: false,
            context_menu: true,
            collapsed_folders: Vec::new(),
            ctrl_enter: "newline".into(),
            shift_enter: true,
            palette: "tango".into(),
            bright: 0,
            confirm_close: true,
            compact_list: false,
            sftp_hist: 8,
            confirm_sftp_delete: true,
            confirm_sftp_overwrite: false,
            check_update: true,
            skip_update: String::new(),
            edit_cmd: String::new(),
            sftp_window: "embedded".into(),
            swap_copy_paste: false,
            software_render: false,
        }
    }
}

pub struct AppSettings {
    path: PathBuf,
    pub inner: Settings,
}

impl AppSettings {
    pub fn load(dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let path = dir.join("settings.json");
        let inner = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<Settings>(&s).ok())
            .unwrap_or_default();
        Ok(Self { path, inner })
    }

    pub fn set(&mut self, s: Settings) -> Result<(), String> {
        self.inner = s;
        let tmp = self.path.with_file_name("settings.json.tmp");
        let data = serde_json::to_string_pretty(&self.inner).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, data).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &self.path).map_err(|e| e.to_string())
    }
}

#[tauri::command]
pub fn get_settings(store: State<'_, Mutex<AppSettings>>) -> Settings {
    store.lock().unwrap().inner.clone()
}

#[tauri::command]
pub fn set_settings(
    app: AppHandle,
    store: State<'_, Mutex<AppSettings>>,
    settings: Settings,
) -> Result<(), String> {
    store.lock().unwrap().set(settings.clone())?;
    let _ = app.emit("settings-changed", &settings);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_settings_file_gets_ctrl_enter_default() {
        let dir = std::env::temp_dir().join(format!("lterm-settings-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("settings.json"),
            r#"{"fontFamily":"Mono","fontSize":16,"copyOnSelect":false,"confirmMultiLine":true,"asideHidden":true,"contextMenu":true,"collapsedFolders":["生产"]}"#,
        )
        .unwrap();
        let st = AppSettings::load(&dir).unwrap();
        assert_eq!(st.inner.font_size, 16);
        assert_eq!(st.inner.file_font_size, 13, "老配置缺 fileFontSize 应取默认值");
        assert_eq!(st.inner.file_font_family, "", "老配置缺 fileFontFamily 应默认为空");
        assert_eq!(st.inner.ctrl_enter, "newline", "老配置缺字段应取默认值");
        assert!(st.inner.shift_enter, "老配置缺 shiftEnter 应默认与 Ctrl+Enter 同处理");
        assert_eq!(st.inner.palette, "tango", "老配置缺 palette 应取默认值");
        assert_eq!(st.inner.bright, 0);
        assert!(st.inner.confirm_close, "老配置缺 confirmClose 应默认弹确认");
        assert!(st.inner.check_update, "老配置缺 checkUpdate 应默认开检查");
        assert!(st.inner.confirm_sftp_delete, "老配置缺 confirmSftpDelete 应默认弹确认");
        assert!(!st.inner.confirm_sftp_overwrite, "老配置缺 confirmSftpOverwrite 应默认静默覆盖");
        assert_eq!(st.inner.skip_update, "", "老配置没有跳过版本的概念");
        assert_eq!(st.inner.edit_cmd, "", "老配置缺 editCmd 应默认空串");
        assert_eq!(st.inner.sftp_window, "embedded", "老配置缺 sftpWindow 应默认内嵌");
        assert!(!st.inner.swap_copy_paste, "老配置缺 swapCopyPaste 应默认不反转复制/粘贴快捷键");
        assert!(!st.inner.software_render, "老配置缺 softwareRender 应默认用 WebGL 渲染");

        let mut s = st.inner.clone();
        s.ctrl_enter = "same".into();
        s.shift_enter = false;
        let mut app = AppSettings::load(&dir).unwrap();
        app.set(s).unwrap();
        let re = AppSettings::load(&dir).unwrap();
        assert_eq!(re.inner.ctrl_enter, "same");
        assert!(!re.inner.shift_enter);
        std::fs::remove_dir_all(&dir).ok();
    }
}
