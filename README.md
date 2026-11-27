# gmod_launcher

Порт `src/launcher_main` (Source SDK 2013) на Rust, настроенный под Garry's Mod (AppID 4000).

## Что внутри
- `src/main.rs` — весь лаунчер (Windows + Linux)
- `build.rs` + `res/launcher.rc` — иконка в exe и экспорты для NVIDIA/AMD
- `res/` — иконки (`launcher.ico` = mod_hl2mp.ico, замени на свою)
- `reference/main.cpp` — оригинальный код для сверки

## Сборка (Windows)
```
rustup target add i686-pc-windows-msvc
cargo build --release --target i686-pc-windows-msvc
```
Для x86-64 ветки GMod (`x86-64` beta в Steam):
```
cargo build --release --target x86_64-pc-windows-msvc
```
(в этом случае launcher.dll ищется в `bin\win64`). Exe можно положить в корень GMod или в `bin\win64` — корень игры определяется автоматически.

Нужны: Rust + Visual Studio Build Tools (MSVC и Windows SDK — rc.exe для иконки).

## Запуск
Положи `gmod_launcher.exe` в корень GMod (`steamapps/common/GarrysMod`), запусти при открытом Steam:
```
gmod_launcher.exe -windowed -console
```
Если `-game` не указан, добавляется `-game garrysmod`.
Для тестов используй `-insecure`, чтобы не нарваться на VAC.

## Отличия от оригинала
- AppID 243750 (SDK 2013 MP) заменён на 4000 (Garry's Mod).
- Если Steam API недоступен, но exe лежит в папке игры, берётся папка exe.
- Перед запуском текущая папка = папка игры (чтобы работал `-game garrysmod`).
- Вызовы Steam идут через flat API (`SteamAPI_ISteamApps_*`), нужен новый steam_api.dll.
- Автоперезапуск в 64-бит сохранён, но у GMod нет `bin/x64/server.dll`, так что сработает только с `-force64bit`.
- Linux-часть (hl2.sh) перенесена, но не проверена.
