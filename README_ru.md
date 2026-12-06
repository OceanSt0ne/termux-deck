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
устанавливается: Vulkan-загрузчик, ICD-манифест и переопределения DLL получает
только процесс игры.

Два фронтенда используют общий конвейер запуска `tdeck-core`:

* терминальный интерфейс `ratatui` для обычных сессий Termux;
* нативное окно `imgui` для живых сессий Wayland или X11.

Бинарник выбирает подходящий автоматически, либо вы задаёте его флагом. При
первом запуске TermuxDeck сам создаёт раскладку данных, а драйверы, раннеры и
наборы DXVK находит без ручной настройки.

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
* **Ноль настройки.** Каждый запуск сам создаёт дерево каталогов, контейнер
  `default` Win64 и виртуальный драйвер `system`, поэтому игра работает ещё до
  импорта собственных драйверов.

## Архитектура

| Крейт | Роль |
|---|---|
| `tdeck-core` | модели, TOML-хранилище, определение сессии, изоляция драйверов / контейнеров / DXVK, конвейер запуска |
| `tdeck-tui` | терминальный фронтенд на `ratatui` + `crossterm` |
| `tdeck-gui` | фронтенд `imgui-rs`; бэкенд SDL2 + GLES включён по умолчанию |
| `tdeck-cli` | бинарник `tdeck`, подкоманды и автовыбор фронтенда |

Бэкенд SDL2 включён по умолчанию: `crates/tdeck-cli` объявляет
`default = ["sdl2"]`, поэтому обычная сборка `cargo build --release` содержит и
TUI, и нативное окно. Сборка только с TUI — с флагом `--no-default-features`;
SDL2 всё равно нужен для сборки по умолчанию.

## Требования

Android aarch64 внутри Termux. Обязательно:

```bash
pkg install rust git clang pkg-config vulkan-headers libandroid-shmem
```

Опционально, в зависимости от того, что вы используете:

```bash
pkg install sdl2 mesa                # native GUI (SDL2 + GLES), default build
pkg install wine                     # a system Wine runner
pkg install termux-x11-nightly       # headless mode (termux-x11)
pkg install x11-repo                 # if a package needs the X11 repository
pkg install curl tar unzip zstd xz binutils   # discovery / Remote Hub helpers
```

`sdl2` и `mesa` нужны для сборки по умолчанию с нативным окном; без SDL2
собирайте с `--no-default-features`. `wine` даёт системный раннер,
`termux-x11-nightly` — режим без дисплея, `x11-repo` — дополнительные пакеты.
`curl`, `tar`, `unzip`, `zstd`, `xz` и `binutils` нужны авто-обнаружению и
Remote Hub для скачивания и распаковки архивов.

Box64 и FEX-Emu — необязательные трансляторы CPU. Установите их сами и
положите сборку в `runners/` (см. раздел «Раннеры»).

## Установка

Обычная сборка: TUI и нативное окно, SDL2 включён по умолчанию.

```bash
git clone https://github.com/OceanSt0ne/termux-deck
cd termux-deck
cargo build --release                # TUI + native GUI (SDL2 is the default)
install -Dm755 target/release/tdeck "$PREFIX/bin/tdeck"
```

Сборка только с TUI, если SDL2 нет или нативное окно не нужно:

```bash
cargo build --release --no-default-features
install -Dm755 target/release/tdeck "$PREFIX/bin/tdeck"
```

Релизный профиль использует тонкий LTO, одну единицу кодогенерации и вырезает
символы. Вместо `install` можно запускать `target/release/tdeck` напрямую.

## Быстрый старт

```bash
tdeck                               # first run bootstraps the data root and opens a frontend
tdeck init --sample                 # optional: write games/example.toml
tdeck import-driver turnip-25 ~/drivers/turnip   # add a custom driver
tdeck list                          # every profile and its components
tdeck doctor                        # session, tools, paths, /dev/shm
tdeck --tui                         # force the terminal UI
tdeck --gui                         # force the native window
tdeck run example                   # launch one game, no interface
```

Первый запуск `tdeck` создаёт корень данных и контейнер `default` Win64.
Отдельная команда `init` делает то же самое идемпотентно, а с `--sample` пишет
`games/example.toml`, если файла ещё нет. `tdeck list` и `tdeck doctor`
завершаются с кодом `2`, когда какой-то профиль не разбирается, поэтому удобны
в скриптах.

## Нулевая конфигурация и авто-обнаружение

Каждый вызов `tdeck` проверяет и при необходимости создаёт
`~/.local/share/termux-deck/{drivers,runners,dxvk,containers,games,cache,logs}`
и контейнер `default` Win64 с маркером `.tdeck-container.toml`. Команда `init`
остаётся идемпотентной, а `init --sample` дополнительно пишет
`games/example.toml`, если его нет.

Виртуальный драйвер `system` всегда стоит первым в списке. Он запускается без
переопределения `VK_ICD_FILENAMES` и `LD_LIBRARY_PATH`, поэтому использует
Vulkan и Mesa хоста. `games/example.toml` и новые профили указывают
`driver = "system"` и работают ещё до импорта собственного драйвера.

Авто-обнаружение просматривает `/sdcard/Download`, `$HOME`, `$HOME/TermuxDeck`,
`$PREFIX/lib`, `$PREFIX/opt`, `$HOME/mesa*` и `$HOME/kgsl*`. Оно распознаёт:

* каталоги драйверов с `lib/libvulkan_*.so`;
* каталоги раннеров с `bin/wine` или `bin/wine64`;
* каталоги с DLL DXVK.

Найденные архивы `.tar.zst`, `.tzst`, `.tar.xz`, `.txz`, `.tar.gz`, `.tgz`,
`.zip` и `.deb` распаковываются в `cache/`, после чего импортируются. Проход
идемпотентен, работает только с локальными файлами и пропускает скрытые
каталоги, `.git`, `target`, `node_modules` и собственный корень данных. Запуск:
`i` в TUI либо «Драйверы и раннеры» → авто-сканирование или импорт по пути в
GUI.

## Remote Hub

Каталог источников — `hub.toml` в корне данных. Встроены
`K11MCH1/AdrenoToolsDrivers` (Turnip), `doitsujin/dxvk`,
`HansKristian-Work/vkd3d-proton`, `ptitSeb/box64`,
`GloriousEggroll/wine-ge-custom` и `AndreRH/hangover`.

Источник задаётся именем из каталога, строкой `owner/repo` или прямой ссылкой
на архив. Для `owner/repo` берётся последний релиз через GitHub API, а среди
ассетов предпочитаются архивы и файлы с ключевыми словами `kind`, `android`,
`aarch64` и `arm64`. Загрузка идёт через `curl`, затем архив распаковывается и
импортируется. Свои записи добавляются в `hub.toml` как `[[sources]]` с видом
`driver`, `runner` или `dxvk`:

```toml
# ~/.local/share/termux-deck/hub.toml
[[sources]]
name = "turnip-main"
kind = "driver"
repo = "K11MCH1/AdrenoToolsDrivers"
asset = "turnip"
description = "Turnip Vulkan driver for Adreno"

[[sources]]
name = "dxvk-latest"
kind = "dxvk"
repo = "doitsujin/dxvk"

[[sources]]
name = "my-runner"
kind = "runner"
url = "https://example.com/wine-build.tar.zst"
```

Сеть используется только при явном запуске загрузки. Точки входа: `m` в TUI и
вкладка Remote Hub в GUI.

## Профили игр

Каждая игра — один TOML-файл `games/<id>.toml`. Схема плоская, с
необязательной таблицей `[env]` в конце. Полный пример:

```toml
id = "witcher3"                       # optional; defaults to the file name
title = "The Witcher 3"
executable = "C:/Games/Witcher3/bin/x64/witcher3.exe"
args = ["-skipIntro"]

container = "witcher"                 # directory under containers/
driver = "system"                     # "system" (host Vulkan) or a drivers/ entry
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
| `id` | нет | имя файла | идентификатор профиля; буквы, цифры, `.`, `-`, `_` |
| `title` | да | — | отображаемое имя |
| `executable` | да | — | абсолютный путь, `C:/...` или путь относительно `drive_c` контейнера |
| `args` | нет | `[]` | дополнительные аргументы игры |
| `container` | нет | `default` | имя контейнера Wine |
| `driver` | да | — | `system` или каталог драйвера в `drivers/` |
| `dxvk` | нет | нет | релиз DXVK в `dxvk/`; `none` не трогает префикс |
| `resolution` | нет | `1280x720` | `WIDTHxHEIGHT`; 320–7680 × 240–4320 |
| `runner` | нет | `wine` | `wine`, `system` или каталог в `runners/` |
| `arch` | нет | `win64` | `win64` или `win32` |
| `working_dir` | нет | каталог исполняемого файла | рабочий каталог процесса |
| `description` | нет | нет | произвольная заметка для интерфейса |
| `[env]` | нет | пусто | переменные только для процесса игры; перекрывают всё остальное |

Значение `driver = "system"` допустимо, а блок `[env]` имеет последнее слово.
Создавать и удалять контейнеры, а также сохранять и удалять профили можно прямо
из TUI и GUI.

## Командная строка

| Команда | Что делает |
|---|---|
| `tdeck` | открывает TUI вне сессии дисплея, нативное окно — в Wayland/X11 |
| `tdeck --tui` | принудительно терминальный интерфейс |
| `tdeck --gui` | принудительно нативное окно; ошибка, если оно не собрано или нет живой сессии Wayland/X11 |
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
окно `imgui`, если бэкенд SDL2 был собран, иначе откатывается к TUI с подсказкой
о сборке. В сессии без дисплея Termux всегда открывается TUI.

В нативном окне есть вкладки **Библиотека**, **Контейнеры**, **Драйверы и
раннеры** и **Remote Hub**, а также модальные окна добавления игры, нового
контейнера, авто-сканирования и импорта, загрузки с GitHub или по URL и
редактирования `[env]`.

Клавиши терминала:

| Клавиша | Действие |
|---|---|
| `Up` / `k` | предыдущая игра |
| `Down` / `j` | следующая игра |
| `Tab` / `Shift+Tab` | переключение вкладок библиотеки и логов |
| `Enter` | запуск выбранной игры |
| `a` | добавить игру |
| `e` | редактировать выбранную игру |
| `n` | новый контейнер |
| `i` | импорт и авто-обнаружение |
| `m` | Remote Hub |
| `d` / `D` | следующий / предыдущий драйвер |
| `c` / `C` | следующий / предыдущий контейнер |
| `q` / `Esc` | выход |

В модальном окне `Esc` закрывает его, `Tab`, `Shift+Tab`, `Up` и `Down`
переводят фокус между полями, `Enter` отправляет форму, а `Backspace` и обычный
ввод редактируют значение.

Нативное окно:

| Ввод | Действие |
|---|---|
| клик по игре | выбрать её |
| `F5` или кнопка запуска | запустить выбранную игру |
| выпадающий список драйвера | сменить изолированный драйвер |
| выпадающий список контейнера | сменить контейнер Wine |
| выпадающий список DXVK | сменить набор DLL или выбрать `none` |
| панель логов | живой вывод Wine |

Окно занимает всю клиентскую область, не имеет заголовка и не сохраняет
раскладку в `imgui.ini`.

## Сессии и headless-режим

TermuxDeck ищет живой сокет дисплея в `$XDG_RUNTIME_DIR`, затем в `$PREFIX/tmp`
(в Termux нет `/dev/shm` и нет сессии входа):

* **Wayland** — живой сокет `wayland-*`. Игра идёт обычным окном;
  `WAYLAND_DISPLAY` и `DISPLAY` передаются.
* **X11** — живой сокет X11. Игра идёт обычным окном на этом дисплее.
* **Без дисплея** — дисплея нет. TermuxDeck запускает `termux-x11 :0 -ac`, ждёт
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
`libvulkan_*.so` (и обычно библиотеки EGL/GLES). Виртуальный драйвер `system`
всегда стоит первым в списке и запускается без переопределения
`VK_ICD_FILENAMES` и `LD_LIBRARY_PATH`, то есть на Vulkan и Mesa хоста. Импорт
собственного драйвера:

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
переопределяется через `--root DIR` или `TERMUX_DECK_HOME`. Корень и все его
подкаталоги создаются автоматически при первом запуске.

```text
~/.local/share/termux-deck/
├── drivers/<name>/lib/*.so + icd.json
├── runners/<name>/            # Wine, Proton-GE, Box64, FEX-Emu
├── dxvk/<name>/x64/ + x32/    # DXVK / VKD3D-Proton DLLs
├── containers/<name>/         # a full WINEPREFIX
├── games/<id>.toml            # one profile per game
├── cache/                     # downloads and extracted archives
├── hub.toml                   # Remote Hub catalogue
└── logs/
```

`cache/` хранит скачанные и распакованные архивы, а `hub.toml` — каталог
источников Remote Hub.

## Устранение неполадок

* **`native GUI not compiled in`** — пересоберите с настройками по умолчанию
  (`cargo build --release`). Если вы собирали с `--no-default-features`, это
  ожидаемо; для окна нужен SDL2.
* **`driver '<name>' not found`** — импортируйте драйвер через
  `tdeck import-driver` или укажите `driver = "system"`. `tdeck list` показывает
  компоненты каждого профиля.
* **Загрузка из Remote Hub не работает** — установите `curl`, `tar`, `unzip`,
  `zstd`, `xz` и `binutils`, проверьте сеть и синтаксис `hub.toml`;
  `tdeck doctor` покажет, какие инструменты видны.
* **Авто-обнаружение ничего не находит** — проверьте корни сканирования,
  положите распакованный драйвер с `lib/libvulkan_*.so` в один из них или
  импортируйте его по пути через GUI.
* **termux-x11 не стартует** — установите `termux-x11-nightly`, убедитесь, что
  `$PREFIX/tmp` доступен для записи, и проверьте, какой каталог времени
  выполнения видит `tdeck doctor`.
* **Чёрное окно или падение внутри Wine** — попробуйте другой драйвер, меньшее
  `resolution` или задайте `WINEDEBUG=+d3d` в `[env]`. Принудительно задайте
  сессию через `TERMUX_DECK_SESSION`, чтобы исключить проблемы определения.
* **Ошибки профилей** — `tdeck list` и `tdeck doctor` печатают файл и ошибку
  разбора; они завершаются с кодом `2`, если какой-то профиль невалиден.

## Лицензия

MIT. См. [LICENSE](LICENSE).
