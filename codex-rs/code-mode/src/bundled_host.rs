use std::path::Path;
use std::path::PathBuf;
use std::sync::OnceLock;

use codex_install_context::InstallContext;

/// 单文件发行包中内置 Code Mode host 的内部入口。
pub const BUNDLED_HOST_ARG: &str = "--local3-code-mode-host";
static BUNDLED_HOST_PROGRAM: OnceLock<PathBuf> = OnceLock::new();

/// 只由包含官方 host 入口的二进制在启动时登记。
pub fn register_bundled_host(program: PathBuf) {
    let _ = BUNDLED_HOST_PROGRAM.set(program);
}

pub fn default_host_program() -> PathBuf {
    let installed = InstallContext::current().code_mode_host_program();
    if installed.is_file() {
        installed
    } else {
        BUNDLED_HOST_PROGRAM.get().cloned().unwrap_or(installed)
    }
}

pub fn is_bundled_host(program: &Path) -> bool {
    BUNDLED_HOST_PROGRAM.get().map(PathBuf::as_path) == Some(program)
}

