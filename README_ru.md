[English](README.md) | [Русский](README_ru.md)

# TermuxDeck

Нативный игровой лаунчер для **Termux** на Android aarch64, написанный на Rust.
Без proot, chroot и root: один бинарник, один каталог данных, один изолированный
Wine-префикс на игру.

```
┌─ TermuxDeck ────────────────────────────────┐
│  Games              │  Details              │
│  > The Witcher 3    │  Container: witcher   │
│    Hollow Knight    │  Driver:    turnip-25 │
│    Portal           │  DXVK:      2.5.3     │
│                     │  [Enter] launch       │
└─────────────────────────────────────────────┘
```

## Что это

TermuxDeck запускает Windows-игры через Wine или Proton-GE поверх Box64 или
FEX-Emu. У каждой игры собственный стек графических драйверов, собственный
Wine-контейнер и собственное окружение. В `$PREFIX/lib` ничего не
устанавливается: Vulkan-загрузчик, ICD-манифест и DLL-переопределения получает
только процесс игры.

Два фронтенда используют общий конвейер запуска `tdeck-core`:

* терминальный интерфейс `ratatui` для обычных сессий Termux;
* нативное окно `imgui` для живых сессий Wayland или X11.

Бинарник выбирает нужный автоматически, либо вы задаёте его флагом.

## Зачем TermuxDeck

* **Изоляция драйверов.** Драйвер — это каталог с `libvulkan_*.so`. TermuxDeck
  генерирует приватный `icd.json` с абсолютным `library_path` и передаёт
  `VK_ICD_FILENAMES`, `VK_DRIVER_FILES` и `LD_LIBRARY_PATH` только этой игре.
  Переключение Turnip, Mesa KGSL или программного рендеринга не ломает другие
  игры и не трогает системный префикс.
* **Один контейнер на игру или общий.** Контейнер — это полноценный
  `WINEPREFIX`. Укажите нескольким профилям одно имя `container`, если они
  совместимы, или заведите отдельный префикс каждой игре.
* **Корректная работа с сессией.** Без сервера дисплея TermuxDeck запускает
  `termux-x11`, ждёт его сокет, выводит на передний план Android-активность и
  запускает игру на виртуальном рабочем столе Wine. В Wayland или X11 игра
  открывается обычным окном, которым управляет композитор.
* **Чистое окружение.** Дочерний процесс стартует из явного белого списка
  (`PATH`, `HOME`, переменные дисплея, звук), а не из всего окружения Termux.
  Значения `[env]` профиля имеют последнее слово.

## Архитектура

| Крейт | Роль |
|---|---|
| `tdeck-core` | модели, TOML-хранилище, определение сессии, изоляция драйверов / контейнеров / DXVK, конвейер запуска |
| `tdeck-tui` | терминальный фронтенд на `ratatui` + `crossterm` |
| `tdeck-gui` | фронтенд `imgui-rs`; бэкенд SDL2 + GLES включается фичей |
| `tdeck-cli` | бинарник `tdeck`, подкоманды и автовыбор фронтенда |

Бэкенд SDL2 опционален. Обычная сборка `cargo build --release` даёт рабочий
бинарник только с TUI и без зависимости от SDL2; `--features sdl2` добавляет
нативное окно.

## Требования

Android aarch64 внутри Termux. Обязательно:

```bash
pkg install rust git clang pkg-config vulkan-headers libandroid-shmem
```

Опционально, в зависимости от того, что вы используете:

```bash
pkg install sdl2 mesa                # native GUI (SDL2 + GLES)
pkg install wine                     # a system Wine runner
pkg install termux-x11-nightly       # headless mode (termux-x11)
pkg install x11-repo                 # if a package needs the X11 repository
```

Box64 и FEX-Emu — необязательные трансляторы CPU. Установите их сами и
положите сборку в `runners/` (см. раздел «Раннеры»).

## Установка

Сборка бинарника только с TUI:

```bash
git clone https://github.com/OceanSt0ne/termux-deck
cd termux-deck
cargo build --release
install -Dm755 target/release/tdeck "$PREFIX/bin/tdeck"
```

Сборка с нативным окном imgui (нужен `sdl2`):

```bash
cargo build --release --features sdl2
install -Dm755 target/release/tdeck "$PREFIX/bin/tdeck"
```

Релизный профиль использует тонкий LTO, одну единицу кодогенерации и
вырезает символы.

## Быстрый старт

```bash
tdeck init --sample                 # create the data layout + example profile
tdeck import-driver turnip-25 ~/drivers/turnip   # copy a driver, write icd.json
tdeck list                          # show every profile and its components
tdeck doctor                        # session, tools, paths, /dev/shm
tdeck                               # auto frontend
tdeck --tui                         # force the terminal UI
tdeck --gui                         # force the native window (needs sdl2 build)
tdeck run example                   # launch one game, no interface
```

`init` идемпотентен: создаёт дерево каталогов и контейнер `default` Win64, а с
`--sample` пишет `games/example.toml`, если его ещё нет. `list` и `doctor`
завершаются с кодом `2`, когда какой-то профиль не разбирается, поэтому удобны
в скриптах.

## Профили игр

Каждая игра — один TOML-файл: `games/<id>.toml`. Схема плоская, с
необязательной таблицей `[env]` в конце. Полный пример:

```toml
id = "witcher3"                       # optional; defaults to the file name
title = "The Witcher 3"
executable = "C:/Games/Witcher3/bin/x64/witcher3.exe"
args = ["-skipIntro"]

container = "witcher"                 # directory under containers/
driver = "turnip-25"                  # directory under drivers/
dxvk = "2.5.3"                        # optional; directory under dxvk/
resolution = "1280x720"               # used for the headless virtual desktop
runner = "wine"                       # "wine" / "system", or a runners/ entry
arch = "win64"                        # "win64" or "win32"
working_dir = "C:/Games/Witcher3/bin/x64"
description = "DX12 build with DXVK 2.5.3"

[env]
BOX64_DYNAREC_BIGBLOCK = "1"
MESA_VK_WSI_PRESENT_MODE = "mailbox"
WINEDEBUG = "-all"
```

Справочник полей:

| Ключ | Обязателен | По умолчанию | Значение |
|---|---|---|---|
| `id` | нет | имя файла | id профиля; буквы, цифры, `.`, `-`, `_` |
| `title` | да | — | отображаемое имя |
| `executable` | да | — | абсолютный путь, `C:/...` или путь относительно `drive_c` контейнера |
| `args` | нет | `[]` | дополнительные аргументы игры |
| `container` | нет | `default` | имя контейнера Wine |
| `driver` | да | — | каталог драйвера в `drivers/` |
| `dxvk` | нет | нет | релиз DXVK в `dxvk/`; `none` не трогает префикс |
| `resolution` | нет | `1280x720` | `WIDTHxHEIGHT`; 320–7680 × 240–4320 |
| `runner` | нет | `wine` | `wine`, `system` или каталог в `runners/` |
| `arch` | нет | `win64` | `win64` или `win32` |
| `working_dir` | нет | каталог exe | рабочий каталог процесса |
| `description` | нет | нет | произвольная заметка для интерфейса |
| `[env]` | нет | пусто | переменные только для процесса игры |

## Командная строка

| Команда | Что делает |
|---|---|
| `tdeck` | открывает TUI вне сессии дисплея, нативное окно — в Wayland/X11 |
| `tdeck --tui` | принудительно терминальный интерфейс |
| `tdeck --gui` | принудительно нативное окно; ошибка без живой сессии Wayland/X11 |
| `tdeck --root DIR` | явный корень данных для этого запуска |
| `tdeck run <game-id>` | запускает один профиль и передаёт его вывод |
| `tdeck init [--sample]` | создаёт раскладку, контейнер `default` и пример |
| `tdeck import-driver <name> <dir> [--force]` | копирует драйвер и генерирует `icd.json` |
| `tdeck list` | печатает профили с контейнером, драйвером, DXVK и разрешением |
| `tdeck doctor` | печатает сессию, GUI-бэкенд, счётчики, пути инструментов и `/dev/shm` |
| `tdeck --version` / `tdeck --help` | версия и полная справка |

`--root` глобальный и работает с любой подкомандой. `--tui` и `--gui`
конфликтуют намеренно. Корень данных также задаётся через `TERMUX_DECK_HOME`.

## Фронтенды и клавиши

TUI доступен всегда. В живой сессии Wayland или X11 `tdeck` открывает нативное
окно imgui, если бэкенд SDL2 был собран, иначе откатывается к TUI (с подсказкой
о сборке). В обычной headless-сессии Termux всегда открывается TUI.

Клавиши терминала:

| Клавиша | Действие |
|---|---|
| `Up` / `k` | предыдущая игра |
| `Down` / `j` | следующая игра |
| `Tab` / `Shift+Tab` | переключение Library / Logs |
| `Enter` | запуск выбранной игры |
| `d` / `D` | следующий / предыдущий драйвер |
| `c` / `C` | следующий / предыдущий контейнер |
| `q` / `Esc` | выход |

Нативное окно:

| Ввод | Действие |
|---|---|
| клик по игре | выбрать её |
| `F5` или **Launch** | запустить выбранную игру |
| комбо Driver | сменить изолированный драйвер |
| комбо Container | сменить контейнер Wine |
| комбо DXVK | сменить набор DLL или выбрать `none` |
| панель логов | живой вывод Wine |

Окно занимает всю клиентскую область, не имеет заголовка и не сохраняет
раскладку в `imgui.ini`.

## Сессии и headless-режим

TermuxDeck ищет живой сокет дисплея в `$XDG_RUNTIME_DIR`, затем в `$PREFIX/tmp`
(в Termux нет `/dev/shm` и нет login-сессии):

* **Wayland** — живой сокет `wayland-*`. Игра идёт обычным окном;
  `WAYLAND_DISPLAY` и `DISPLAY` передаются.
* **X11** — живой сокет X11. Игра идёт обычным окном на этом дисплее.
* **Headless** — дисплея нет. TermuxDeck запускает `termux-x11 :0 -ac`, ждёт
  сокет до 15 секунд, стартует Android-активность
  `com.termux.x11/com.termux.x11.MainActivity` и запускает
  `wine explorer /desktop=TermuxDeck,<resolution> <exe> <args>`. После выхода
  игры выполняет `wineserver -k` и останавливает только тот X-сервер, который
  запустил сам.

Определение можно переопределить для диагностики:

```bash
TERMUX_DECK_SESSION=wayland tdeck
TERMUX_DECK_SESSION=x11 tdeck --gui
TERMUX_DECK_SESSION=headless tdeck --tui
```

## Драйверы

Драйвер — это каталог `drivers/<name>/` с папкой `lib/`, где лежит
`libvulkan_*.so` (и обычно библиотеки EGL/GLES). Импорт:

```bash
tdeck import-driver turnip-25 ~/Downloads/turnip
```

Источником может быть корень драйвера (с `lib/`) или сам каталог библиотек.
TermuxDeck копирует его в `drivers/turnip-25/lib`, находит Vulkan-библиотеку
(предпочитая Turnip / Freedreno) и пишет `drivers/turnip-25/icd.json` с
абсолютным путём:

```json
{
  "file_format_version": "1.0.0",
  "ICD": {
    "api_version": "1.3.0",
    "library_path": "/home/you/.local/share/termux-deck/drivers/turnip-25/lib/libvulkan_freedreno.so"
  }
}
```

При запуске игра получает `VK_ICD_FILENAMES`, `VK_DRIVER_FILES` и приватный
`LD_LIBRARY_PATH`. В `$PREFIX/lib` ничего не записывается.

## Раннеры

Поле `runner` выбирает способ вызова Wine:

* `wine` или `system` — `wine` и `wineserver`, найденные в `PATH`.
* любое другое имя — каталог `runners/<name>/`. TermuxDeck ищет `bin/wine`,
  `bin/wine64`, `files/bin/wine`, `files/bin/wine64`, `wine` или `wine64`, а
  также соответствующий `wineserver`.

Бинарник Box64 или FEX-Emu внутри каталога раннера используется как обёртка,
поэтому `runner = "proton-ge-9-20"` превращается в `box64 wine ...`, когда эта
сборка этого требует.

## DXVK и VKD3D

Положите релиз в `dxvk/<name>/` с папками `x64/` (или `x86_64/`) и, при
наличии, `x32/` (или `x86/`, `win32/`) с DLL. Выбирайте его на игру через
`dxvk = "<name>"`. Перед запуском TermuxDeck синхронизирует эти DLL в
`system32` и `syswow64` контейнера, записывает в `.tdeck-dxvk.toml` в корне
префикса ровно те файлы, которыми владеет, и добавляет
`WINEDLLOVERRIDES=d3d9,d3d10core,d3d11,dxgi,d3d12,d3d12core=n,b`. Смена
сборки заменяет только DLL TermuxDeck; отключение DXVK не трогает префикс.

## Окружение

Окружение дочернего процесса строится из белого списка (`PATH`, `HOME`,
`LANG`, локаль, `TERM`, `TMPDIR`/`TEMP`/`TMP`, `USER`, `LOGNAME`, `SHELL`,
`XDG_RUNTIME_DIR`, `PULSE_SERVER`, `ANDROID_ROOT`, `ANDROID_DATA`) плюс:

1. `WINEPREFIX`, `WINEARCH`, переменные дисплея для найденной сессии;
2. `VK_ICD_FILENAMES` / `VK_DRIVER_FILES` / `LD_LIBRARY_PATH` драйвера;
3. `WINEDLLOVERRIDES`, если выбран DXVK;
4. блок `[env]` профиля, который перекрывает всё перечисленное.

Имена переменных — ASCII-буквы, цифры, `_` или `.`.

## Раскладка данных

Всё живёт в одном корне: по умолчанию `~/.local/share/termux-deck`,
переопределяется через `--root DIR` или `TERMUX_DECK_HOME`.

```text
~/.local/share/termux-deck/
├── drivers/<name>/lib/*.so + icd.json
├── runners/<name>/            # Wine, Proton-GE, Box64, FEX-Emu
├── dxvk/<name>/x64/ + x32/    # DXVK / VKD3D-Proton DLLs
├── containers/<name>/         # a full WINEPREFIX
├── games/<id>.toml            # one profile per game
└── logs/
```

## Устранение неполадок

* **`wine` не найден** — установите Wine (`pkg install wine`) или положите
  сборку в `runners/<name>/` и укажите это имя в `runner`. `tdeck doctor`
  покажет, что видно.
* **`native GUI not compiled in`** — установите SDL2 и пересоберите с
  `cargo build --release --features sdl2`.
* **`driver '<name>' not found`** — импортируйте его через
  `tdeck import-driver` или исправьте поле `driver`. `tdeck list` показывает
  компоненты каждого профиля.
* **termux-x11 не стартует** — установите `termux-x11-nightly`, убедитесь, что
  `$PREFIX/tmp` доступен для записи, и проверьте каталог runtime в
  `tdeck doctor`.
* **Чёрное окно или падение внутри Wine** — попробуйте другой драйвер, меньшее
  `resolution` или задайте `WINEDEBUG=+d3d` в `[env]`. Принудительно задайте
  сессию через `TERMUX_DECK_SESSION`, чтобы исключить проблемы определения.
* **Ошибки профилей** — `tdeck list` и `tdeck doctor` печатают файл и ошибку
  разбора; они завершаются с кодом `2`, если какой-то профиль невалиден.

## Лицензия

MIT. См. [LICENSE](LICENSE).
