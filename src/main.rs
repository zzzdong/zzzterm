// GUI subsystem on Windows: avoids attaching/allocating a console window when
// the released .exe is launched from Explorer.
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    zzzterm::ui::run();
}
