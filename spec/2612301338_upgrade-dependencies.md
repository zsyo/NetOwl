# 依赖版本升级(eframe 0.38 / rusqlite 0.44 / windows 0.101 等)

## 任务目标

将核心依赖升级到最新稳定版,跟进破坏性 API 变更,保持 Windows 10+ 只读连接监控与流量地图功能不变。

## 方案要点

- `eframe` 0.37.0 → 0.38.1:egui 0.38 将 `ColorImage` 内部字段私有化,图标纹理统一走 `ColorImage::from_rgba_unmultiplied`;`Grid` 默认启用条纹与 `TableStyle::cell_margin`,各数据页 Grid 保持 `.striped(false)` 与显式 `.spacing(...)`,避免默认条纹破坏既有自绘行样式。
- `rusqlite` 0.40.2 → 0.44.0:bundled SQLite 升至 3.55.0;破坏性变更集中在 VTab 与 `Statement::column_names` 返回迭代器,项目仅使用常规查询与事务 API,无适配需求。
- `windows` 0.62.2 → 0.101.0:显式补 `Win32_System_LibraryLoader` feature(`GetModuleHandleW`);与 `egui-winit -> accesskit_windows` 间接依赖的 `windows` 0.62 共存。
- `tray-icon` 0.26.1 → 0.29.0:`MenuEvent::set_event_handler` 接收 `Arc<dyn Fn>`,`src/platform/tray.rs` 将事件转发闭包包入 `Arc`。
- 同步升级 `serde` 1.0.230、`serde_json` 1.0.157、`toml` 1.2.3、`rfd` 0.18,刷新 `Cargo.lock`,更新 `AGENTS.md` 中的 egui 版本记录。

## 完成标准

- `cargo check --all-targets`、`cargo clippy --all-targets`、`cargo test` 全部通过。
- 未提交改动与本 spec 一并作为单个依赖升级提交。

## 验证结果

- `cargo check --all-targets`:通过。
- `cargo clippy --all-targets`:零警告。
- `cargo test`:7 项单测全部通过,0 失败。
- 注:本机 `build.rs` 经 `winresource` 探测 `rc.exe` 时会触发对 `reg.exe` 的安全策略拦截,验证时通过 `RC_PATH` 显式指定 Windows SDK 的 `rc.exe` 完成(不改动构建脚本)。
