//! 开机自启动:按进程权限选择机制。管理员令牌经任务计划程序 COM 接口
//! 注册登录触发的最高权限任务(免 UAC)——Run 键启动需要提权的程序会被
//! Windows 静默跳过;标准用户经 HKCU Run 键(登录后普通权限运行)。
//!
//! 管理员路径不调用 schtasks.exe 子进程:部分安全软件(如火绒)将
//! `schtasks /Create /SC ONLOGON /RL HIGHEST` 命令行判为木马持久化特征
//! 直接拦截,COM 接口经计划任务服务注册,不产生该命令行。

use std::path::Path;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HANDLE, RPC_E_CHANGED_MODE,
};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
    RegSetValueExW,
};
use windows::Win32::System::TaskScheduler::{
    IExecAction, ILogonTrigger, ITaskFolder, ITaskService, TaskScheduler, TASK_ACTION_EXEC,
    TASK_CREATE_OR_UPDATE, TASK_LOGON_INTERACTIVE_TOKEN, TASK_RUNLEVEL_HIGHEST, TASK_TRIGGER_LOGON,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{BSTR, HSTRING, HRESULT, Interface, PCWSTR};

/// HKCU 自启动 Run 键(标准用户路径;管理员用户迁移到计划任务后仅作清理)
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
/// 计划任务名(管理员令牌路径,登录触发)
const TASK_NAME: &str = "NetOwl";
/// 静默启动参数:自启动拉起时主窗口不弹出,仅托盘运行(main.rs 解析)
pub const MINIMIZED_ARG: &str = "--minimized";
/// 安装器交接参数:NSIS 安装包"附加选项"页勾选"开机自启动"后以此参数启动,
/// 应用置位 config.general.autostart 并经 sync_autostart 落地
pub const AUTOSTART_ON_ARG: &str = "--autostart-on";

/// 设置开机自启动:开启 = 管理员令牌注册登录触发的最高权限计划任务(任务
/// 以最高权限静默启动,不弹 UAC;成功后清理 Run 键历史残留),标准用户写
/// Run 值(普通权限运行);关闭 = 删除任务并清理 Run 键残留,各自"已不
/// 存在"均视作达成。返回是否达成目标态;失败由调用方择机重试
pub fn set_enabled(enable: bool) -> bool {
    if enable {
        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!("[Autostart] 读取本进程路径失败,自启动未应用: {e}");
                return false;
            }
        };
        let command = format!("\"{}\" {MINIMIZED_ARG}", exe.display());
        let done = if is_elevated() {
            tracing::debug!("[Autostart] 管理员令牌:经 COM 注册登录触发计划任务 {command}");
            let created = match register_logon_task(&exe, MINIMIZED_ARG) {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!("[Autostart] 注册自启动计划任务失败: {e}");
                    false
                }
            };
            created && delete_run_value()
        } else {
            tracing::debug!("[Autostart] 标准用户令牌:写 Run 键 {command}");
            write_run_value(&command)
        };
        if done {
            tracing::info!("[Autostart] 开机自启动已开启");
        }
        done
    } else {
        tracing::debug!("[Autostart] 关闭自启动:清理计划任务与 Run 键");
        let task_gone = if logon_task_exists() {
            match delete_logon_task() {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!("[Autostart] 删除自启动计划任务失败: {e}");
                    false
                }
            }
        } else {
            true
        };
        let done = task_gone && delete_run_value();
        if done {
            tracing::info!("[Autostart] 开机自启动已关闭");
        }
        done
    }
}

/// 当前进程是否以管理员令牌运行(与 rules::wfp::is_elevated 同源;平台层
/// 独立持有,避免反向依赖规则模块)
fn is_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if let Err(e) = OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) {
            tracing::debug!("[Autostart] 打开进程令牌失败,按标准用户处理: {e}");
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret = 0u32;
        if let Err(e) = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elev as *mut _ as *mut core::ffi::c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret,
        ) {
            tracing::debug!("[Autostart] 读取令牌提权状态失败,按标准用户处理: {e}");
            let _ = CloseHandle(token);
            return false;
        }
        let _ = CloseHandle(token);
        elev.TokenIsElevated != 0
    }
}

/// 在当前工作线程建立 COM 会话并连接本机任务计划服务,把服务与根文件夹
/// 交给闭包;COM 初始化与反初始化严格配对(本函数由工作线程调用)
fn with_task_service<T>(
    op: impl FnOnce(&ITaskService, &ITaskFolder) -> windows::core::Result<T>,
) -> windows::core::Result<T> {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let initialized = hr == HRESULT(0);
        // RPC_E_CHANGED_MODE = 线程已以 STA 初始化, COM 仍可用,但不由本函数释放
        if !initialized && hr != RPC_E_CHANGED_MODE {
            hr.ok()?;
        }
        let result = (|| {
            let service: ITaskService =
                CoCreateInstance(&TaskScheduler, None, CLSCTX_LOCAL_SERVER)?;
            let empty = VARIANT::default();
            service.Connect(&empty, &empty, &empty, &empty)?;
            let folder = service.GetFolder(&BSTR::from("\\"))?;
            op(&service, &folder)
        })();
        if initialized {
            CoUninitialize();
        }
        result
    }
}

/// 经 Task Scheduler COM 注册登录触发的最高权限任务(等价 schtasks
/// /Create /TN NetOwl /TR "\"exe\" --minimized" /SC ONLOGON /RL HIGHEST /F)
fn register_logon_task(exe: &Path, args: &str) -> Result<(), String> {
    let path = exe.display().to_string();
    let name = BSTR::from(TASK_NAME);
    with_task_service(|service, folder| unsafe {
        let def = service.NewTask(0)?;
        let info = def.RegistrationInfo()?;
        info.SetAuthor(&BSTR::from(crate::APP_NAME))?;
        info.SetDescription(&BSTR::from("NetOwl 登录自启动"))?;
        // 当前登录用户交互式令牌 + 最高权限:登录时免 UAC 静默拉起
        let principal = def.Principal()?;
        principal.SetLogonType(TASK_LOGON_INTERACTIVE_TOKEN)?;
        principal.SetRunLevel(TASK_RUNLEVEL_HIGHEST)?;
        // 登录触发器
        let trigger = def.Triggers()?.Create(TASK_TRIGGER_LOGON)?;
        let _: ILogonTrigger = trigger.cast()?;
        // 执行动作:Path 与 Arguments 分开设置,避免命令行拼接歧义
        let action = def.Actions()?.Create(TASK_ACTION_EXEC)?;
        let exec: IExecAction = action.cast()?;
        exec.SetPath(&BSTR::from(path.as_str()))?;
        exec.SetArguments(&BSTR::from(args))?;
        // TASK_CREATE_OR_UPDATE 覆盖同名任务(等价 /F)
        let empty = VARIANT::default();
        folder.RegisterTaskDefinition(
            &name,
            &def,
            TASK_CREATE_OR_UPDATE.0,
            &empty,
            &empty,
            TASK_LOGON_INTERACTIVE_TOKEN,
            &empty,
        )?;
        Ok(())
    })
    .map_err(|e| format!("COM 注册任务失败: {e}"))
}

/// 经 COM 查询自启动任务是否存在(查询失败按不存在处理)
fn logon_task_exists() -> bool {
    let name = BSTR::from(TASK_NAME);
    with_task_service(|_, folder| unsafe { folder.GetTask(&name).map(|_| ()) }).is_ok()
}

/// 经 COM 删除自启动任务(等价 schtasks /Delete /TN NetOwl /F)
fn delete_logon_task() -> Result<(), String> {
    let name = BSTR::from(TASK_NAME);
    with_task_service(|_, folder| unsafe { folder.DeleteTask(&name, 0) })
        .map_err(|e| format!("COM 删除任务失败: {e}"))
}

/// 写 Run 键值(标准用户路径):值名 = 应用名,内容 = 带引号 exe 路径 +
/// 静默参数,REG_SZ、UTF-16 null 结尾
fn write_run_value(command: &str) -> bool {
    unsafe {
        let key_name = HSTRING::from(RUN_KEY);
        let mut key = HKEY::default();
        let opened = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(key_name.as_ptr()),
            None,
            KEY_SET_VALUE,
            &mut key,
        );
        if opened.is_err() {
            tracing::warn!("[Autostart] 打开 Run 键失败,自启动未应用: {opened:?}");
            return false;
        }
        let value_name = HSTRING::from(crate::APP_NAME);
        let mut data: Vec<u8> = command
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        data.extend_from_slice(&[0, 0]);
        let written = RegSetValueExW(key, PCWSTR(value_name.as_ptr()), None, REG_SZ, Some(&data));
        if written.is_err() {
            tracing::warn!("[Autostart] 写入 Run 键值失败,自启动未应用: {written:?}");
            let _ = RegCloseKey(key);
            return false;
        }
        let _ = RegCloseKey(key);
        true
    }
}

/// 删除 Run 键值(值不存在同样视为达成)
fn delete_run_value() -> bool {
    unsafe {
        let key_name = HSTRING::from(RUN_KEY);
        let mut key = HKEY::default();
        // 打不开 Run 键通常意味着无值可删,视作达成
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(key_name.as_ptr()),
            None,
            KEY_SET_VALUE,
            &mut key,
        )
        .is_err()
        {
            return true;
        }
        let value_name = HSTRING::from(crate::APP_NAME);
        let result = RegDeleteValueW(key, PCWSTR(value_name.as_ptr()));
        let _ = RegCloseKey(key);
        let done = matches!(result, ERROR_SUCCESS | ERROR_FILE_NOT_FOUND);
        if !done {
            tracing::warn!("[Autostart] 删除 Run 键值失败: {result:?}");
        }
        done
    }
}
