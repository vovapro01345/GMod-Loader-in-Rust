//! Порт `launcher_main/main.cpp` из Source SDK 2013 на Rust, настроенный под Garry's Mod.
//!
//! Что делает (как и оригинал):
//!   1. Грузит steam_api, пишет steam_appid.txt, инициализирует Steam.
//!   2. Через ISteamApps узнаёт папку установки игры (AppID 4000 = Garry's Mod).
//!   3. Выставляет SDK_EXEC_DIR и дописывает <игра>/bin в PATH.
//!   3b. (Windows) предзагружает все DLL игры (tier0, engine, libcef, client, server…), лог — gmod_launcher_preload.log.
//!   4. Грузит <игра>/bin/launcher.dll и вызывает экспорт `LauncherMain`.
//!   5. (Windows, 32-бит) умеет перезапускаться в 64-бит версию (_win64.exe).
//!   6. (Linux) запускает hl2.sh из папки игры.

#![cfg_attr(windows, windows_subsystem = "windows")]
#![allow(non_upper_case_globals)]
#![allow(dead_code)]

use std::{
    env,
    ffi::{c_char, c_void, CStr},
    fs,
    path::{Path, PathBuf},
    process,
};

use libloading::{Library, Symbol};

// ---------------------------------------------------------------------------
// Настройки под игру
// ---------------------------------------------------------------------------

/// Garry's Mod на Steam.
const GMOD_APPID: u32 = 4000;

/// Папка игры (-game), если пользователь не указал свою.
const DEFAULT_GAME: &str = "garrysmod";

/// Версия интерфейса ISteamApps (как STEAMAPPS_INTERFACE_VERSION в оригинале).
const STEAMAPPS_INTERFACE_VERSION: &[u8] = b"STEAMAPPS_INTERFACE_VERSION008\0";

// PLATFORM_BIN_DIR: у 32-бит GMod launcher.dll лежит в bin/, у x86-64 ветки — в bin/win64/.
#[cfg(all(windows, target_pointer_width = "64"))]
const PLATFORM_BIN_DIR: &[&str] = &["bin", "win64"];
#[cfg(not(all(windows, target_pointer_width = "64")))]
const PLATFORM_BIN_DIR: &[&str] = &["bin"];

/// <base>\bin[\win64] — собирается по компонентам, чтобы слэши были «родные» (важно для LoadLibraryEx).
fn platform_bin(base: &Path) -> PathBuf {
    let mut p = base.to_path_buf();
    for part in PLATFORM_BIN_DIR {
        p.push(part);
    }
    p
}

#[cfg(all(windows, target_pointer_width = "64"))]
const STEAM_API_LIB: &str = "steam_api64.dll";
#[cfg(all(windows, target_pointer_width = "32"))]
const STEAM_API_LIB: &str = "steam_api.dll";
#[cfg(unix)]
const STEAM_API_LIB: &str = "libsteam_api.so";

#[cfg(windows)]
const LAUNCHER_LIB: &str = "launcher.dll";
#[cfg(unix)]
const LAUNCHER_LIB: &str = "launcher.so";

// ---------------------------------------------------------------------------
// Подсказки драйверам NVIDIA Optimus / AMD PowerXpress (экспортируются из exe)
// ---------------------------------------------------------------------------

#[cfg(windows)]
#[no_mangle]
pub static NvOptimusEnablement: u32 = 0x0000_0001;

#[cfg(windows)]
#[no_mangle]
pub static AmdPowerXpressRequestHighPerformance: i32 = 1;

// ---------------------------------------------------------------------------
// Утилиты
// ---------------------------------------------------------------------------

/// Имя в консоли и в свойствах exe (см. res/launcher.rc).
const APP_NAME: &str = "Garry's Mod by:Real_Studio";

/// Параметр запуска: открыть консоль лаунчера с логами.
const CONSOLE_ARG: &str = "-launcher_console";

#[cfg(windows)]
static CONSOLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Пишет строку в консоль лаунчера (если она включена).
#[cfg(windows)]
fn clog(msg: &str) {
    use std::io::Write;
    if CONSOLE.load(std::sync::atomic::Ordering::Relaxed) {
        let mut out = std::io::stdout();
        for line in msg.lines() {
            let _ = writeln!(out, "[launcher] {line}");
        }
        let _ = out.flush();
    }
}

/// Создаёт окно консоли (у exe subsystem=windows, своей консоли нет).
#[cfg(windows)]
fn init_console() {
    use windows_sys::Win32::System::Console::{AllocConsole, SetConsoleOutputCP, SetConsoleTitleW};

    unsafe {
        if AllocConsole() == 0 {
            return;
        }
        SetConsoleOutputCP(65001); // UTF-8
        let title: Vec<u16> = APP_NAME.encode_utf16().chain(std::iter::once(0)).collect();
        SetConsoleTitleW(title.as_ptr());
    }
    CONSOLE.store(true, std::sync::atomic::Ordering::Relaxed);
    clog(&format!("{APP_NAME}"));
}

/// Выводит в консоль всё, что движок пишет в console.log (-condebug).
#[cfg(windows)]
fn spawn_log_tail(path: PathBuf) {
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::time::Duration;

    // Старый лог не нужен: движок создаст новый.
    let _ = fs::remove_file(&path);

    std::thread::spawn(move || {
        let mut pos = 0u64;
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let Ok(mut f) = fs::File::open(&path) else { continue };
            let Ok(len) = f.metadata().map(|m| m.len()) else { continue };
            if len < pos {
                pos = 0; // файл пересоздали
            }
            if len == pos || f.seek(SeekFrom::Start(pos)).is_err() {
                continue;
            }
            let mut buf = Vec::new();
            if Read::by_ref(&mut f).take(len - pos).read_to_end(&mut buf).is_ok() {
                pos += buf.len() as u64;
                let mut out = std::io::stdout();
                let _ = out.write_all(String::from_utf8_lossy(&buf).as_bytes());
                let _ = out.flush();
            }
        }
    });
}

#[cfg(windows)]
fn has_token(cmd: &[u8], token: &str) -> bool {
    cmd.split(|b| b.is_ascii_whitespace())
        .any(|t| t == token.as_bytes())
}

#[cfg(windows)]
fn fatal(msg: &str) -> ! {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

    clog(&format!("FATAL: {msg}"));

    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let text = wide(msg);
    let title = wide("Launcher Error");
    unsafe {
        MessageBoxW(0, text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR);
    }
    process::exit(1);
}

#[cfg(unix)]
fn fatal(msg: &str) -> ! {
    eprintln!("Launcher Error: {msg}");
    process::exit(1);
}

/// Аналог Launcher_LoadModule: LoadLibraryEx(..., LOAD_WITH_ALTERED_SEARCH_PATH).
#[cfg(windows)]
fn load_module(path: &Path) -> Result<Library, libloading::Error> {
    unsafe {
        libloading::os::windows::Library::load_with_flags(
            path,
            libloading::os::windows::LOAD_WITH_ALTERED_SEARCH_PATH,
        )
        .map(Library::from)
    }
}

/// Аналог Launcher_LoadModule: dlopen(..., RTLD_NOW).
#[cfg(unix)]
fn load_module(path: &Path) -> Result<Library, libloading::Error> {
    unsafe {
        libloading::os::unix::Library::open(Some(path), libloading::os::unix::RTLD_NOW)
            .map(Library::from)
    }
}

/// Корень игры. Обычно это папка с exe (как GetBaseDir в оригинале), но если exe лежит
/// глубже (например GarrysMod\bin\win64), поднимаемся вверх, пока не найдём <корень>\bin[\win64]\launcher.dll.
fn exe_dir() -> PathBuf {
    let exe = env::current_exe().unwrap_or_else(|e| fatal(&format!("Failed to get exe path: {e}")));
    let start = exe
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| fatal("Failed to get exe directory"));

    for dir in start.ancestors().take(4) {
        if platform_bin(dir).join(LAUNCHER_LIB).is_file() {
            return dir.to_path_buf();
        }
    }
    start
}

// ---------------------------------------------------------------------------
// Steam: поиск папки установки игры
// ---------------------------------------------------------------------------

/// Аналог LoadSteam + GetGameInstallDir + UnloadSteam.
fn query_install_dir(root: &Path) -> Result<PathBuf, String> {
    let steam_path = platform_bin(root).join(STEAM_API_LIB);
    let lib = load_module(&steam_path).map_err(|e| {
        format!(
            "Not able to load Steam API. Is {} missing?\n\n{e}",
            steam_path.display()
        )
    })?;

    // Делаем steam_appid.txt (как в оригинале — в текущей папке).
    let _ = fs::write("steam_appid.txt", format!("{GMOD_APPID}\n"));

    unsafe {
        let init: Symbol<unsafe extern "C" fn() -> bool> = lib
            .get(b"SteamAPI_Init\0")
            .map_err(|_| "SteamAPI_Init was not available!".to_string())?;

        if !init() {
            return Err("SteamAPI_Init failed! Is Steam running?".to_string());
        }

        // Всё, что после Init, оборачиваем, чтобы гарантированно вызвать Shutdown.
        let result = (|| -> Result<PathBuf, String> {
            let get_user: Symbol<unsafe extern "C" fn() -> i32> = lib
                .get(b"SteamAPI_GetHSteamUser\0")
                .map_err(|_| "SteamAPI_GetHSteamUser not present!".to_string())?;

            let find_interface: Symbol<unsafe extern "C" fn(i32, *const c_char) -> *mut c_void> =
                lib.get(b"SteamInternal_FindOrCreateUserInterface\0")
                    .map_err(|_| "SteamInternal_FindOrCreateUserInterface not present!".to_string())?;

            let apps = find_interface(
                get_user(),
                STEAMAPPS_INTERFACE_VERSION.as_ptr() as *const c_char,
            );
            if apps.is_null() {
                return Err("ISteamApps not present!".to_string());
            }

            // Плоский (flat) API Steamworks — без ручной работы с vtable.
            let is_installed: Symbol<unsafe extern "C" fn(*mut c_void, u32) -> bool> = lib
                .get(b"SteamAPI_ISteamApps_BIsAppInstalled\0")
                .map_err(|_| "SteamAPI_ISteamApps_BIsAppInstalled not present!".to_string())?;
            let get_dir: Symbol<unsafe extern "C" fn(*mut c_void, u32, *mut c_char, u32) -> u32> = lib
                .get(b"SteamAPI_ISteamApps_GetAppInstallDir\0")
                .map_err(|_| "SteamAPI_ISteamApps_GetAppInstallDir not present!".to_string())?;

            let mut len = 0u32;
            let mut buf = vec![0u8; 4096];
            if is_installed(apps, GMOD_APPID) {
                len = get_dir(apps, GMOD_APPID, buf.as_mut_ptr() as *mut c_char, buf.len() as u32);
            }

            if len == 0 {
                return Err(format!(
                    "Garry's Mod ({GMOD_APPID}) must be installed to launch this mod."
                ));
            }

            let dir = CStr::from_bytes_until_nul(&buf)
                .map_err(|_| "Invalid install dir returned by Steam".to_string())?
                .to_string_lossy()
                .into_owned();
            Ok(PathBuf::from(dir))
        })();

        if let Ok(shutdown) = lib.get::<unsafe extern "C" fn()>(b"SteamAPI_Shutdown\0") {
            shutdown();
        }

        result
    }
}

/// Папка игры: через Steam; если не вышло, но exe лежит прямо в папке игры — берём её.
fn resolve_game_dir(root: &Path) -> PathBuf {
    match query_install_dir(root) {
        Ok(dir) => dir,
        Err(err) => {
            if platform_bin(root).join(LAUNCHER_LIB).is_file() {
                root.to_path_buf()
            } else {
                fatal(&err)
            }
        }
    }
}

/// Дописывает <папка>/<bin> в начало PATH.
fn prepend_to_path(dir: &Path) {
    let old = env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![dir.to_path_buf()];
    paths.extend(env::split_paths(&old));
    match env::join_paths(paths) {
        Ok(p) => env::set_var("PATH", p),
        Err(e) => fatal(&format!("Failed to build PATH: {e}")),
    }
}


// ---------------------------------------------------------------------------
// Предзагрузка всех DLL игры (только Windows)
// ---------------------------------------------------------------------------

/// Где искать DLL.
#[cfg(windows)]
#[derive(Clone, Copy)]
enum Loc {
    /// <игра>\bin[\win64]
    Bin,
    /// <игра>\garrysmod\bin[\win64]
    GameBin,
    /// Системная (ищется Windows по имени: System32 / SysWOW64)
    System,
}

#[cfg(windows)]
const SYSTEM_DLLS: &[(Loc, &str)] = &[
    // Системные зависимости (если нет — не страшно, игра принесёт свои)
    (Loc::System, "vcruntime140.dll"),
    (Loc::System, "msvcp140.dll"),
    (Loc::System, "msvcr120.dll"),
    (Loc::System, "msvcp120.dll"),
    (Loc::System, "d3dx9_43.dll"),
];

/// Список в порядке зависимостей: сначала фундамент (tier0, vstdlib), потом остальное.
#[cfg(windows)]
fn preload_list() -> Vec<(Loc, &'static str)> {
    let mut v: Vec<(Loc, &'static str)> = SYSTEM_DLLS.to_vec();

    // 2. Базовые библиотеки Source
    v.extend_from_slice(&[
        (Loc::Bin, "tier0.dll"),
        (Loc::Bin, "vstdlib.dll"),
        (Loc::Bin, "unicode.dll"),
    ]);

    // 5. Steam
    #[cfg(target_pointer_width = "64")]
    v.extend_from_slice(&[(Loc::Bin, "steam_api64.dll")]);
    #[cfg(target_pointer_width = "32")]
    v.extend_from_slice(&[(Loc::Bin, "steam_api.dll")]);

    v.extend_from_slice(&[
        (Loc::Bin, "filesystem_stdio.dll"),
        (Loc::Bin, "inputsystem.dll"),
        (Loc::Bin, "datacache.dll"),
        (Loc::Bin, "engine.dll"),
        // 3. Графика и звук
        (Loc::Bin, "materialsystem.dll"),
        (Loc::Bin, "shaderapidx9.dll"),
        (Loc::Bin, "stdshader_dx9.dll"),
        (Loc::Bin, "studiorender.dll"),
        (Loc::Bin, "vphysics.dll"),
        (Loc::Bin, "vaudio_opus.dll"),
        (Loc::Bin, "vaudio_speex.dll"),
        (Loc::Bin, "soundemittersystem.dll"),
        // 1. VGUI / интерфейс
        (Loc::Bin, "vguimatsurface.dll"),
        (Loc::Bin, "vgui2.dll"),
        (Loc::Bin, "gameui.dll"),
    ]);

    // HTML-меню: Chromium (x86-64 ветка) или Awesomium (32-бит) — НЕ оба сразу.
    #[cfg(target_pointer_width = "64")]
    v.extend_from_slice(&[
        (Loc::Bin, "chrome_elf.dll"),
        (Loc::Bin, "d3dcompiler_47.dll"),
        (Loc::Bin, "libEGL.dll"),
        (Loc::Bin, "libGLESv2.dll"),
        (Loc::Bin, "libcef.dll"),
        (Loc::Bin, "html_chromium.dll"),
    ]);
    #[cfg(target_pointer_width = "32")]
    v.extend_from_slice(&[
        (Loc::Bin, "awesomium.dll"),
        (Loc::Bin, "html_awesomium.dll"),
    ]);

    // 4. Игровая логика и Lua (в GMod они лежат в bin\[win64], не в garrysmod\bin)
    v.extend_from_slice(&[
        (Loc::Bin, "lua_shared.dll"),
        (Loc::Bin, "menusystem.dll"),
        (Loc::Bin, "client.dll"),
        (Loc::Bin, "server.dll"),
    ]);

    v
}

/// Загружает все DLL из списка. Библиотеки намеренно НЕ выгружаются до конца процесса.
/// Лог пишется в <игра>\gmod_launcher_preload.log.
#[cfg(windows)]
fn preload_all(game_dir: &Path) {
    use std::fmt::Write as _;

    let bin = platform_bin(game_dir);
    let game_bin = platform_bin(&game_dir.join(DEFAULT_GAME));

    let mut log = String::new();
    let (mut ok, mut missing, mut failed) = (0u32, 0u32, 0u32);

    for (loc, name) in preload_list() {
        let result = match loc {
            Loc::System => unsafe { Library::new(name) }.map_err(|e| e.to_string()),
            Loc::Bin | Loc::GameBin => {
                let dir = if matches!(loc, Loc::Bin) { &bin } else { &game_bin };
                let path = dir.join(name);
                if !path.is_file() {
                    missing += 1;
                    let _ = writeln!(log, "MISSING  {}", path.display());
                    continue;
                }
                load_module(&path).map_err(|e| e.to_string())
            }
        };

        match result {
            // forget: DLL остаётся в памяти, пока жив процесс (как будто игра сама её загрузила).
            Ok(lib) => {
                ok += 1;
                let _ = writeln!(log, "OK       {name}");
                std::mem::forget(lib);
            }
            Err(e) => {
                // Системные DLL могут отсутствовать — это не ошибка.
                if matches!(loc, Loc::System) {
                    let _ = writeln!(log, "SKIP     {name}");
                } else {
                    failed += 1;
                    let _ = writeln!(log, "FAILED   {name}: {e}");
                }
            }
        }
    }

    let _ = writeln!(log, "\nloaded: {ok}, missing: {missing}, failed: {failed}");
    clog(&log);
    let _ = fs::write(game_dir.join("gmod_launcher_preload.log"), log);
}

// ===========================================================================
// WINDOWS
// ===========================================================================

#[cfg(windows)]
type LauncherMainFn = unsafe extern "C" fn(
    h_instance: isize,
    h_prev_instance: isize,
    cmd_line: *const c_char,
    n_cmd_show: i32,
) -> i32;
// ВАЖНО: "C" (cdecl), а не "system" — в оригинале typedef без WINAPI.

/// Возвращает смещение, с которого в командной строке начинаются аргументы (после имени exe).
#[cfg(windows)]
fn args_offset(cmd: &[u8]) -> usize {
    let mut i = 0;
    if cmd.first() == Some(&b'"') {
        i = 1;
        while i < cmd.len() && cmd[i] != b'"' {
            i += 1;
        }
        i += 1; // закрывающая кавычка
    } else {
        while i < cmd.len() && cmd[i] != b' ' {
            i += 1;
        }
    }
    while i < cmd.len() && cmd[i] == b' ' {
        i += 1;
    }
    i.min(cmd.len())
}

/// Перезапуск в 64-бит версию: foo.exe -> foo_win64.exe (аналог RelaunchAs64Bit).
#[cfg(all(windows, target_pointer_width = "32"))]
fn relaunch_as_64bit(args: &[String]) {
    let Some(first) = args.first() else { return };
    let Some(pos) = first.find(".exe") else { return };

    let mut exe = first.clone();
    exe.replace_range(pos..pos + ".exe".len(), "_win64.exe");

    // _wexecvp на Windows = запустить новый процесс и завершить текущий.
    match process::Command::new(&exe).args(&args[1..]).spawn() {
        Ok(_) => process::exit(0),
        Err(_) => process::exit(1),
    }
}

/// Аналог HandleRelaunching. Для GMod по умолчанию «спит» (нет bin/x64/server.dll),
/// но -force64bit / -force32bit работают как в оригинале.
#[cfg(all(windows, target_pointer_width = "32"))]
fn handle_relaunching() {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, IsWow64Process};

    // На 32-битной Windows перезапускаться некуда.
    let mut wow64 = 0i32;
    let is_64bit_windows =
        unsafe { IsWow64Process(GetCurrentProcess(), &mut wow64) != 0 && wow64 != 0 };
    if !is_64bit_windows {
        return;
    }

    let args: Vec<String> = env::args_os()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();

    let default_game = env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_default();

    let mut game_arg: Option<String> = None;
    let mut next_is_game = false;
    for arg in &args {
        if next_is_game {
            game_arg = Some(arg.clone());
            next_is_game = false;
        } else if arg == "-game" {
            next_is_game = true;
        } else if arg == "-force32bit" {
            return;
        } else if arg == "-force64bit" {
            relaunch_as_64bit(&args);
            return;
        }
    }

    let game = game_arg.unwrap_or(default_game);
    if game.is_empty() {
        return;
    }

    if Path::new(&game)
        .join("bin")
        .join("x64")
        .join("server.dll")
        .is_file()
    {
        relaunch_as_64bit(&args);
    }
}

#[cfg(windows)]
fn main() {
    use windows_sys::Win32::System::{
        Environment::GetCommandLineA, LibraryLoader::GetModuleHandleA,
    };

    let console_mode = env::args().any(|a| a == CONSOLE_ARG);
    if console_mode {
        init_console();
    }

    #[cfg(target_pointer_width = "32")]
    handle_relaunching();

    let root = exe_dir();
    clog(&format!("exe root: {}", root.display()));
    let game_dir = resolve_game_dir(&root);
    clog(&format!("game dir: {}", game_dir.display()));

    env::set_var("SDK_EXEC_DIR", &game_dir);

    let bin_dir = platform_bin(&game_dir);
    // garrysmod/bin на всякий случай тоже в PATH (может быть пустой)
    prepend_to_path(&platform_bin(&game_dir.join(DEFAULT_GAME)));
    prepend_to_path(&bin_dir);

    // Относительные пути (-game garrysmod) считаются от папки игры.
    let _ = env::set_current_dir(&game_dir);

    if console_mode {
        spawn_log_tail(game_dir.join(DEFAULT_GAME).join("console.log"));
    }

    // Предзагрузка всех DLL из списка (отключается флагом -nopreload).
    if !env::args().any(|a| a == "-nopreload") {
        preload_all(&game_dir);
    }

    // STEAM OK ... filesystem not mounted yet
    let launcher_path = bin_dir.join(LAUNCHER_LIB);
    let launcher = load_module(&launcher_path)
        .unwrap_or_else(|e| fatal(&format!("Failed to load the launcher DLL:\n\n{e}")));

    let launcher_main: Symbol<LauncherMainFn> = unsafe { launcher.get(b"LauncherMain\0") }
        .unwrap_or_else(|e| fatal(&format!("LauncherMain not found in launcher.dll:\n\n{e}")));

    // lpCmdLine = командная строка без имени exe.
    let full = unsafe { CStr::from_ptr(GetCommandLineA() as *const c_char) }
        .to_bytes()
        .to_vec();
    let mut cmd = full[args_offset(&full)..].to_vec();

    // Если -game не указан — добавляем garrysmod.
    let has_game = cmd
        .split(|b| b.is_ascii_whitespace())
        .any(|t| t == &b"-game"[..]);
    if !has_game {
        if !cmd.is_empty() {
            cmd.push(b' ');
        }
        cmd.extend_from_slice(format!("-game {DEFAULT_GAME}").as_bytes());
    }

    // В режиме консоли включаем внутриигровую консоль и запись лога движка.
    if console_mode {
        for extra in ["-console", "-condebug"] {
            if !has_token(&cmd, extra) {
                if !cmd.is_empty() {
                    cmd.push(b' ');
                }
                cmd.extend_from_slice(extra.as_bytes());
            }
        }
    }
    clog(&format!("launcher: {}", launcher_path.display()));
    clog(&format!("cmdline: {}", String::from_utf8_lossy(&cmd)));
    cmd.push(0);

    let h_instance = unsafe { GetModuleHandleA(std::ptr::null()) };
    const SW_SHOWNORMAL: i32 = 1;

    let code = unsafe { launcher_main(h_instance, 0, cmd.as_ptr() as *const c_char, SW_SHOWNORMAL) };
    clog(&format!("LauncherMain returned {code}"));
    if console_mode {
        clog("Нажми Enter, чтобы закрыть консоль...");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
    process::exit(code);
}

// ===========================================================================
// LINUX / POSIX
// ===========================================================================

#[cfg(unix)]
fn main() {
    use std::{ffi::OsString, os::unix::process::CommandExt};

    let root = exe_dir();
    let game_dir = resolve_game_dir(&root);

    let executable = game_dir.join("hl2.sh");

    let mut args: Vec<OsString> = env::args_os().skip(1).collect();
    let has_game = args.iter().any(|a| a == "-game");
    if !has_game {
        println!("[Source Mod Launcher] Launching default game: {DEFAULT_GAME}");
        args.push("-game".into());
        args.push(game_dir.join(DEFAULT_GAME).into_os_string());
    }

    // execvp: при успехе сюда уже не возвращаемся.
    let err = process::Command::new(&executable).args(&args).exec();
    fatal(&format!("Failed to exec {}: {err}", executable.display()));
}