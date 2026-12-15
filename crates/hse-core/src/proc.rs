//! 子进程创建工具：Windows 下抑制控制台窗口弹出。
//!
//! GUI（windows_subsystem="windows"）进程用 std::process::Command 拉起
//! 控制台子系统程序（ffmpeg/ffprobe/llama-server 等）时，Windows 会为每个
//! 子进程新建一个 conhost 窗口——一次提取会闪出成百上千个 CMD 黑框。
//! 统一经此模块创建 Command，Windows 上附加 CREATE_NO_WINDOW (0x08000000)，
//! 子进程照常运行、管道照常工作，只是不再分配控制台窗口。

use std::process::Command;

/// 创建不带控制台窗口的 Command（非 Windows 平台等价 Command::new）。
pub fn command_no_window(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(program);
    no_window(&mut cmd);
    cmd
}

/// 为已有 Command 附加“无窗口”创建标志（Windows 专属，其他平台 no-op）。
pub fn no_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW：不创建控制台窗口；不影响 stdout/stderr 管道。
        cmd.creation_flags(0x0800_0000);
    }
    #[cfg(not(windows))]
    let _ = cmd;
    cmd
}
