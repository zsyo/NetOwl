//! 悬浮球数据聚合:活跃进程按 PID 汇总 ETW 实时速率,生成上传/下载双榜。

use std::collections::HashMap;

use eframe::egui;

use super::types::ProcRate;
use super::types::TOP_N;
use crate::model::Connection;
use crate::storage::config::Config;
use crate::ui::conn_visible;

/// 每进程实时速率聚合:按 PID 查 ETW 窗口字节汇总,再按映像名合并,
/// 生成上传/下载 Top-N 两榜。
///
/// 速率源是 `proc_rates`(ETW 逐字节事件按 PID 汇总的 1s 窗口),而非
/// `conn_rates`(连接表快照 × 流回填)——更新器/下载器大量使用短命连接,
/// 这些流在表快照的采样间隙里建立并关闭,连接行字节恒为 0,按连接聚合
/// 会让整个进程从榜单消失;按 PID 聚合则不受连接存活期影响。
///
/// 进程名与图标路径仍取自连接列表(按 PID 索引),过滤口径与连接列表
/// 一致(hide_local/hide_lan):仅让至少有一条可见连接的 PID 入榜。
/// 粒度由"每连接"放宽到"每进程",故某进程同时有公网与被隐藏的本地
/// 连接时,其被隐藏连接的字节也会计入该进程速率(进程级无法拆分)。
/// 未提权时 proc_rates 为空,两榜为空——由绘制层提示。
pub fn collect_proc_rates(
    conns: &[Connection],
    proc_rates: &HashMap<u32, (u64, u64)>,
    config: &Config,
    icon_tex: &HashMap<String, Option<egui::TextureHandle>>,
) -> (Vec<ProcRate>, Vec<ProcRate>) {
    // PID -> (映像名, 首个可用映像路径[图标查找键]);按 PID 去重,
    // 同一进程的多条连接只取一份元数据,避免速率被重复计入。
    let mut pid_meta: HashMap<u32, (&str, Option<&str>)> = HashMap::new();
    for c in conns {
        if !conn_visible(config, c) {
            continue;
        }
        pid_meta
            .entry(c.pid)
            .or_insert((c.process.as_str(), c.proc_path.as_deref()));
    }

    // 按映像名聚合 (down, up, 图标查找键)
    let mut acc: HashMap<&str, (u64, u64, Option<String>)> = HashMap::new();
    for (&pid, &(down, up)) in proc_rates {
        let Some((name, path)) = pid_meta.get(&pid) else {
            // 无可见连接行(仅有短命连接/全被过滤):没有可靠的进程名与
            // 路径来源,不入榜,避免出现空名占位行
            continue;
        };
        let e = acc.entry(name).or_default();
        e.0 += down;
        e.1 += up;
        if e.2.is_none() {
            e.2 = path.map(str::to_owned);
        }
    }

    let rows: Vec<ProcRate> = acc
        .into_iter()
        .map(|(name, (down, up, path))| ProcRate {
            name: name.to_owned(),
            icon: path
                .as_deref()
                .and_then(|p| icon_tex.get(p))
                .cloned()
                .flatten(),
            down,
            up,
        })
        .collect();
    // 两榜各取前 TOP_N:排引用而不是排所有权,避免整表 clone(ProcRate
    // 含 name String 与 icon 的 Arc,克隆纯属浪费)
    let top_by = |rows: Vec<&ProcRate>, down: bool| -> Vec<ProcRate> {
        let mut rows = rows;
        if down {
            rows.sort_by(|a, b| b.down.cmp(&a.down).then_with(|| a.name.cmp(&b.name)));
        } else {
            rows.sort_by(|a, b| b.up.cmp(&a.up).then_with(|| a.name.cmp(&b.name)));
        }
        rows.truncate(TOP_N);
        rows.into_iter().cloned().collect()
    };
    let up_rows = top_by(rows.iter().collect(), false);
    let down_rows = top_by(rows.iter().collect(), true);
    (up_rows, down_rows)
}
