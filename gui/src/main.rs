//! Desktop binary for the shared GUI.
// Windows 发布版隐藏控制台：不隐藏的话双击会弹一个黑框，和 Linux 上启动
// 看到的不是同一个程序（eframe 官方模板同款写法；debug 构建保留控制台看日志）。
#![cfg_attr(all(not(debug_assertions), target_os = "windows"), windows_subsystem = "windows")]

fn main() -> eframe::Result<()> {
    // args_os：args() 遇到非 UTF-8 参数在 Windows 上直接 panic，而路径参数
    // 本来就可能含非法 Unicode。
    let input = std::env::args_os().nth(1).map(std::path::PathBuf::from);
    upmix_gui::run_desktop(input)
}
