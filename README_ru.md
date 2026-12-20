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

TermuxDeck запускает Windows-игры через Wine или Proton-GE, при необходимости
поверх Box64 или FEX-Emu. У каждой игры собственный стек графических драйверов,
собственный Wine-контейнер и собственное окружение. В `$PREFIX/lib` ничего не
устанавливается: Vulkan-загрузчик, ICD-манифест и переопределения DLL получает
только процесс игры.

Два фронтенда используют общий конвейер запуска `tdeck-core`:

* терминальный интерфейс `ratatui` для обычных сессий Termux;
* кокпит `imgui` с тремя основными рабочими областями и вторичными окнами для
  живых сессий Wayland или X11.

Бинарник выбирает подходящий автоматически, либо вы задаёте его флагом. При
первом запуске TermuxDeck сам создаёт раскладку данных, а драйверы, раннеры и
наборы DXVK находит без ручной настройки. Тюнинг графики, Box64 и Wine хранится
рядом с профилем игры, а кокпит показывает живую телеметрию устройства.

## Зачем TermuxDeck

* **Изоляция драйверов.** У драйвера есть Vulkan ICD (`libvulkan_*.so` или AdrenoTools `vulkan.*.so`). TermuxDeck
  генерирует приватный `icd.json` с абсолютным `library_path` и передаёт
  `VK_ICD_FILENAMES`, `VK_DRIVER_FILES` и `LD_LIBRARY_PATH` только этой игре.
  Переключение Turnip, Mesa KGSL или программного рендеринга не ломает другие
  игры и не трогает системный префикс.
* **Один контейнер на игру или общий.** Контейнер — это полноценный
  `WINEPREFIX`. Укажите нескольким профилям одно имя `container`, если они
  совместимы, или заведите отдельный префикс каждой игре.
* **Корректная работа с сессией.** Без сервера дисплея TermuxDeck выводит на
  передний план Android-активность выбранного клиента (`termux-x11-extra` или
  `termux-x11`), запускает его, ждёт сокет и запускает игру на виртуальном
  рабочем столе Wine. В Wayland или X11 игра открывается обычным окном,
  которым управляет композитор.
* **Чистое окружение.** Дочерний процесс стартует из явного белого списка
  (`PATH`, `HOME`, переменные дисплея, звук), а не из всего окружения Termux.
  Значения `[env]` профиля имеют последнее слово, кроме принудительных
  инвариантов сессии.
* **Управление из кокпита.** Нативное окно — это кокпит с фиксированной верхней
  панелью и тремя основными областями: Quick Test & Games, Containers и
  Drivers & Hub, плюс вторичные Advanced Overrides и Logs. Раскладки, горячие
  клавиши и `KILL ALL WINE` доступны без командной строки. TUI остаётся для
  сессий только с терминалом.
* **Тюнинг каждой игры.** Таблица `[tweaks]` хранит флаги Turnip/Mesa, DXVK/VKD3D,
  dynarec Box64 и параметры Wine прямо в профиле. Пресеты от Battery до Mobox
  Extreme задают разумные значения, а `[env]` остаётся последним словом, кроме
  принудительных инвариантов temp/DRI3/preload.
* **Ноль настройки.** Каждый запуск сам создаёт дерево каталогов, контейнер
  `default` Win64 и виртуальный драйвер `system`, поэтому игра работает ещё до
  импорта собственных драйверов.

## Архитектура

| Крейт | Роль |
|---|---|
| `tdeck-core` | модели (включая `tweaks`), TOML-хранилище, определение сессии, изоляция драйверов / контейнеров / DXVK, телеметрия (`telemetry`), автопоиск системных раннеров, альбомное разрешение рабочего стола, `container_runner` для самостоятельного запуска контейнеров, ad-hoc запуск `.exe` (`run_ad_hoc_exe`), смоук-тест Vulkan ICD (`test_driver_icd`) и конвейер запуска |
| `tdeck-tui` | терминальный фронтенд на `ratatui` + `crossterm` |
| `tdeck-gui` | кокпит `imgui-rs`: три основные рабочие области Quick Test & Games, Containers и Drivers & Hub, вторичные окна Advanced Overrides и Logs; бэкенд SDL2 + GLES включён по умолчанию |
| `tdeck-cli` | бинарник `tdeck`, подкоманды (включая `container`, `container exe`, `driver` и `runners`) поверх `container_runner` и автовыбор фронтенда |

Бэкенд SDL2 включён по умолчанию: `crates/tdeck-cli` объявляет
`default = ["sdl2"]`, поэтому обычная сборка `cargo build --release` содержит и
TUI, и кокпит. Сборка только с TUI — с флагом `--no-default-features`; SDL2 всё
равно нужен для сборки по умолчанию.

Телеметрия живёт в `tdeck-core`: она читает `/proc` и `/sys` без root и не
добавляет новых крейтов. Отсутствующие или недоступные файлы просто оставляют
соответствующие поля пустыми.

## Требования

Android aarch64 внутри Termux. Обязательно:

```bash
pkg install rust git clang pkg-config vulkan-headers libandroid-shmem
```

Опционально, в зависимости от того, что вы используете:

```bash
pkg install sdl2 mesa                # native GUI (SDL2 + GLES), default build
pkg install wine                     # a system Wine runner
pkg install termux-x11-nightly       # standard X11 client for desktop launches
pkg install x11-repo                 # if a package needs the X11 repository
pkg install curl tar unzip zstd xz binutils   # discovery / Remote Hub helpers
pkg install vulkan-tools             # tdeck driver test / Test Vulkan ICD
```

`sdl2` и `mesa` нужны для сборки по умолчанию с кокпитом; без SDL2 собирайте с
`--no-default-features`. `wine` даёт системный раннер, `termux-x11-nightly` —
стандартный внешний клиент X11, `x11-repo` — дополнительные пакеты. `curl`,
`tar`, `unzip`, `zstd`, `xz` и `binutils` нужны авто-обнаружению и Remote Hub
для скачивания и распаковки архивов. `vulkan-tools` даёт `vulkaninfo` для
смоук-теста драйвера (`tdeck driver test` и `Test Vulkan ICD`); без него тест
подскажет поставить этот пакет.

Есть два внешних Android-клиента X11: `termux-x11` и `termux-x11-extra`. Их
можно установить одновременно, а `X11Backend` выбирает нужный: `auto` (по
умолчанию), `termux-x11-extra` или `termux-x11`. Стандартный клиент ставится
командой `pkg install termux-x11-nightly`. Extra — это отдельный APK и
сопутствующий пакет; подходящий пакет указан в примечаниях к его релизу. Оба
бинарника лежат в `$PREFIX/bin`, а
`tdeck doctor` печатает статус `x11 extra` и `x11 standard` (`found: <path>` или
`not found`).

Box64 и FEX-Emu — трансляторы CPU. Для x86/x86_64 Wine Box64 обязателен,
native aarch64 Wine работает без него. Рекомендуемый порядок: сначала системные
Termux Wine и Box64 (`pkg install x11-repo tur-repo && pkg install wine-stable box64`),
затем native Hangover/box64-termux из Remote Hub
(`tdeck hub install hangover-termux && tdeck hub install box64-termux`), либо
сборка в `runners/` (см. раздел «Раннеры»). `tdeck doctor` печатает статус
`x11-repo` и `tur-repo`, а когда Wine или Box64 нет — те же строки `hint` и
`no-pkg`.

Новых пакетов для кокпита и телеметрии не требуется. Телеметрия работает по
лучшему усилию: она читает `/proc` и `/sys` без root, а на части ядер нужных
файлов может не быть — тогда поля остаются пустыми.

## Установка

Обычная сборка: TUI и кокпит, SDL2 включён по умолчанию.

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
tdeck driver test system            # smoke-test the host Vulkan ICD
tdeck container exe default /sdcard/Download/game.exe   # run an .exe without a profile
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

* каталоги драйверов с `lib/libvulkan_*.so` или AdrenoTools `meta.json` + `vulkan.*.so`;
* каталоги раннеров с `bin/wine` или `bin/wine64`;
* каталоги с DLL DXVK.

Отдельно `auto_discover` и `doctor` сканируют готовые системные Wine:
`<PREFIX>/opt/hangover-wine/bin/hangover-wine`, `<PREFIX>/bin/hangover-wine`,
`<PREFIX>/glibc/bin/wine`, `<PREFIX>/bin/wine` (и `wine64`, если `wine` нет).
Найденное регистрируется как раннеры `hangover-wine`, `glibc-wine` и
`system-wine` (подписи `system hangover-wine` и т.п.) вместе с `wineserver`
рядом или `$PREFIX/bin/wineserver`. `tdeck doctor` печатает раздел
`system runners` со списком имён и путей-кандидатов, а ручной симлинк не нужен.

Найденные архивы `.tar.zst`, `.tzst`, `.tar.xz`, `.txz`, `.tar.gz`, `.tgz`,
`.zip` и `.deb` распаковываются в `cache/`, после чего импортируются. Проход
идемпотентен, работает только с локальными файлами и пропускает скрытые
каталоги, `.git`, `target`, `node_modules` и собственный корень данных. Запуск:
`i` в TUI либо авто-сканирование или импорт по пути в кокпите.

## Remote Hub

Каталог источников — `hub.toml` в корне данных; если файла нет, используется
встроенный каталог. Встроенный каталог содержит только native-источники для
Bionic/Termux, в таком порядке:

| Источник | Вид | Что даёт |
|---|---|---|
| `hangover-termux` (`alexvorxx/hangover-termux`) | runner | native Hangover Wine для Termux Bionic без proot — рекомендуется; ассет `hangover` |
| `box64-termux` (`wirawira941/box64-termux`) | runner | готовый Box64 для Termux ARM64 — рекомендуется; ассет `termux_arm64` |
| `purple-turnip` (`MrPurple666/purple-turnip`) | driver | драйвер Purple Turnip Vulkan для Adreno; ассет `turnip` |
| `termux-desktop-turnip` (`sabamdarif/termux-desktop`) | driver | Mesa Freedreno/Turnip для Termux ARM64; ассет `mesa-freedreno` |
| `DXVK` (`doitsujin/dxvk`) | DXVK | Direct3D 9/10/11 → Vulkan |
| `dxvk-sarek` (`pythonlover02/DXVK-Sarek`) | DXVK | DXVK-Sarek для Vulkan 1.1/1.2; ассет `sarek` |

TUI и кокпит показывают одни и те же шесть встроенных источников Hub из core:
`hangover-termux`, `box64-termux`, `purple-turnip`, `termux-desktop-turnip`,
`DXVK` и `dxvk-sarek`.

## WinHub catalogs

Встроенный каталог теперь включает Winlator catalogs и GPU driver repos,
расширяя общий до_COUNT до 14 builtin sources. Winlator catalog entries are
converted from release tags into `contents.json`/`pack.json` entries; their
`type`, `verName`/`versionName`, `verCode`, `remoteUrl`/`url`, and `channel`
fields map to release versions.

- **Winlator catalogs:**
  - `winhub-banner` → `The412Banner/winlator-contents` `contents.json`
  - `winhub-stevenmxz` → `StevenMXZ/Winlator-Contents` `contents.json`
  - `winhub-arihany` → `Arihany/WinlatorWCPHub` `pack.json`
- **GPU driver repos:**
  - `k11mch1-drivers`
  - `winnative-drivers`
  - `banners-turnip`
  - `whitebelyash-drivers`
  - `stevenmxz-drivers`

`tdeck hub versions <id>` печатает до 15 тегов релизов с подходящими ассетами
и метаданными каталоговых записей; `tdeck hub install <id> --version <verName>`
устанавливает конкретный catalog entry (например, `tdeck hub install winhub-banner --version dxvk-3.2.1`).

TUI `[5] Remote Hub` категорийный фильтр переключается клавишей `c` через
`All`, `GPU Drivers`, `DXVK`, `D7VK`, `VKD3D`, `Box64`, `WOWBox64`, `FEXCore`,
`Wine`, `Proton`. Клавиша `/` осуществляет поиск по каталогу, `r` — принудительное
обновление, а пиккер показывает отфильтрованные записи.

`.wcp`, `.wcp.xz`, `.wcp.zst`, `.tzst` и `.tar.zst` архивыDetected by magic
bytes (zstd/xz/gzip/bzip2/raw tar/zip). The contained `profile.json` is parsed
and components are routed as follows:
  - DXVK/D7VK → `dxvk/<name>`
  - VKD3D → `vkd3d/<name>`
  - Box64/WOWBox64/FEXCore → `translators/<name>`
  - Wine/Proton → `runners/<name>` via the AdrenoTools bridge

No false `arm64` filename rejection is applied for `.wcp`/`.zip` files (Windows
PE DLLs / translators work on aarch64); Banners/WinNative Linux/Wayland variants
are filtered, and standard Android zips are preferred.

```toml
# ~/.local/share/termux-deck/hub.toml
[[sources]]
name = "winhub-banner"
kind = "runner"
repo = "The412Banner/winlator-contents"
```

Источник задаётся именем из каталога, строкой `owner/repo` или прямой ссылкой
на архив. Для `owner/repo` по умолчанию берётся последний релиз через GitHub
API, но релиз можно закрепить: `tdeck hub versions <id_or_repo>` печатает до
15 тегов, дату публикации, если она есть, подходящие имена ассетов и
`(source build)`, когда подходящего бинарника в релизе нет (в частности, у
сборок Box64 из исходников). Выбор ассета зависит от источника. Файлы только с
контрольными суммами или исходниками отклоняются. Для Termux Desktop нужен
ассет `arm64`/`aarch64`, Purple Turnip предпочитает ARM-сборки, Hangover
принимает Termux-сборку `bionic` с ассетом `hangover`, Box64 требует
`aarch64`/`arm64` с ассетом `termux_arm64`, DXVK-Sarek требует `sarek`.
Официальный DXVK берётся из своего `.tar.gz` с DLL x64/x32.

`tdeck hub install <id_or_repo> [--kind driver|runner|dxvk] [--version <tag>]
[--asset <name>]` без флагов по-прежнему ставит последний релиз; `--version`
берёт конкретный тег, а `--asset` — точное имя ассета из этого релиза.
Установленный каталог получает тег: строчное имя источника плюс тег, например
`runners/hangover-termux-11.23`, `drivers/purple-turnip-v26.1.0` или
`dxvk/dxvk-2.5.3`. Так несколько версий одного раннера, драйвера или DXVK живут
рядом. Box64 остаётся в `runners/box64-<tag>/bin/box64`.

`.adpkg`, `.deb`, `.wcp`, `.wcp.xz`, `.tar.bz2` и обычный `.tar` определяются
по расширению или по magic и распаковываются. `.deb` распаковывается через
`ar x` и затем `data.tar.*`. Загрузка идёт через `curl`; прогресс не парсит
stderr, а отдельный монитор каждые 150 мс читает размер файла и заголовок
`Content-Length`, поэтому процент, объём и скорость обновляются плавно.
Архивы драйверов ставятся в `drivers/<source>-<tag>/lib/` со сгенерированным
`icd.json`, архивы раннеров — в `runners/<source>-<tag>/`, а DXVK — в
`dxvk/<source>-<tag>/`.

Если в релизе Box64 есть бинарник `aarch64`/`arm64`, он ставится в
`runners/box64-<tag>/bin/box64`; иначе скачивается `tarball_url` релиза и
сборка идёт через
`cmake -B build -DTERMUX=1 -DARM_DYNAREC=ON -DCMAKE_BUILD_TYPE=RelWithDebInfo`,
затем `cmake --build build -j<nproc>`, и результат ставится по тому же пути.
Для сборки нужны `cmake` и `clang`; строки `[XX%]` транслируются как
`Compiling Box64 (CMake)`. Системный `$PREFIX/bin/box64` при bootstrap
регистрируется как `runners/box64-system/bin/box64`, а если Box64 не найден,
лог запуска предлагает `pkg install tur-repo && pkg install box64`.
Свои записи добавляются в `hub.toml` как `[[sources]]` с видом `driver`,
`runner` или `dxvk`:

```toml
# ~/.local/share/termux-deck/hub.toml
[[sources]]
name = "turnip-main"
kind = "driver"
repo = "MrPurple666/purple-turnip"
asset = "turnip"
description = "Purple Turnip Vulkan driver for Adreno"

[[sources]]
name = "dxvk-latest"
kind = "dxvk"
repo = "doitsujin/dxvk"

[[sources]]
name = "my-runner"
kind = "runner"
url = "https://example.com/wine-build.tar.zst"
```

Сеть используется только при явном запуске загрузки. Точки входа: модальное
окно **Remote Hub** в кокпите со списком встроенных репозиториев (описание,
категория `Driver`/`Runner`/`DXVK`, кнопка `Install` и поля для своего
`owner/repo` или URL). `Fetch Versions` загружает список релизов выбранного
источника в фоне, селектор `Version / Release` показывает тег и подходящие
ассеты, а `Install Selected Version` ставит закреплённый тег; установка
последнего релиза остаётся, а статус и ошибки идут в Logs →
`LIVE LOG`. Крупные загрузки показывают живую полосу прогресса и в Remote Hub,
и в Logs: имя, процент, объём и скорость; после передачи она
сообщает `Extracting`, а для сборки Box64 из исходников — `Compiling Box64
(CMake)`. В TUI на вкладке `[4] Remote Hub` клавиша `v` или `Enter` на
выбранном источнике открывает выбор версии, `Up`/`Down` (`j`/`k`) листают теги,
`Enter` ставит ровно этот тег, `Esc` закрывает. `i` по-прежнему ставит
последний релиз, а `/` открывает форму своего источника (`m` в Library
открывает Remote Hub). CLI `tdeck hub list` печатает каталог,
`tdeck hub versions <id_or_repo>` — релизы, а
`tdeck hub install <id_or_repo> [--kind driver|runner|dxvk] [--version <tag>]
[--asset <name>]` скачивает и устанавливает запись.

Списки релизов кешируются для каждого источника на 10 минут. Клавиша `r` на
`[4] Remote Hub` (или внутри выбора версии) принудительно обновляет список с
GitHub; обычное открытие и установка используют кеш. `tdeck hub versions`
использует тот же кеш; принудительно обновляет список только `r` в TUI.
Релизы без скачиваемых
бинарных ассетов не показываются, а установка такого тега возвращает понятную
ошибку «no downloadable binary asset».

## Cockpit GUI

Фронтенд `imgui` — это кокпит в стиле Lazarus. По умолчанию видны три основные
рабочие области, а вторичные окна скрыты, пока их не откроют. Фиксированная
верхняя панель содержит кнопки `[1] Quick Test`, `[2] Containers`,
`[3] Drivers`, `[4] Advanced` и `[5] Logs`: она переключает области, показывает
индикатор сессии и чипы телеметрии, а кнопка `KILL ALL WINE` завершает процессы
Wine.

| Область | Заголовок | Содержимое |
|---|---|---|
| **Quick Test & Games** | `Quick Test & Games` | список игр, поиск, карточка игры, добавление, правка и удаление профиля, запуск и выбор `perf_preset`; блок `QUICK TEST` с полем произвольного `.exe` (подсказка `/sdcard/Download/game.exe`), кнопкой `Run .exe` и чекбоксом `Benchmark HUD (DXVK_HUD=fps,gpuload,devinfo)` |
| **Containers** | `Hangar - Containers & Overrides` | поиск префиксов, статус, `Launch Desktop`, `File Manager`, `WineCfg`, `Regedit`, `Cmd`, `Kill Prefix`, `Delete Container` и сохранённые значения Driver/Runner/DXVK/X11/resolution |
| **Drivers & Hub** | `Drivers & Hub` | поиск и список драйверов, `Test Vulkan ICD`, ограниченная панель результата, компактный список источников HUB с `Open Remote Hub` и `Auto-Scan`, сборки DXVK, контейнер и раннер выбранной игры, Turnip/Mesa, DXVK/VKD3D и Display |

Вторичные окна, скрытые по умолчанию:

| Окно | Заголовок | Содержимое |
|---|---|---|
| **Advanced Overrides** | `Advanced Overrides` | тюнинг Box64/Wine; `Box64 DynaRec (Advanced)` по умолчанию свёрнут |
| **Logs** | `Avionics Telemetry - Live Logs & System Monitor` | живой лог с фильтрами и системный монитор: RAM, CPU, частота GPU KGSL, uptime и число процессов Wine/Box64 |

Раскладки: `Default Cockpit` показывает области 1–3, `Containers Focus` — 2–3,
`Full Tuning` — все пять. `F5` запускает выбранную игру. Модальные формы: Add
Game, New Container, Auto-Scan/Import, Remote Hub и Edit. Тема: глубокая
тактическая подложка `#0B0E14`, панели `#121721`, циановый акцент `#00E5FF`,
янтарные предупреждения `#FFB300`.

Область **Containers** (заголовок `Hangar - Containers & Overrides`) показывает
карточки контейнеров с поиском: arch, число игр, статус (`RUNNING` и число
процессов либо `stopped`), версия Windows и сохранённые значения — драйвер,
раннер, DXVK, разрешение, клиент X11 и пресет.
Видимые действия: `Launch Desktop` (`explorer /desktop=TermuxDeck,<resolution>`),
`File Manager`, `WineCfg`, `Regedit`, `Cmd`, `Kill Prefix`
(`wineserver -k` в пределах `WINEPREFIX`), `+ New Container`, клонирование и
красная кнопка `Delete Container`. Первый клик взводит её в
`Confirm Delete '<name>'`, второй удаляет контейнер, а `Cancel` или `Esc`
отменяет. Игры, которые использовали контейнер, переводятся в контейнер
`default`, их профили сохраняются. В коде
`tdeck_core::containers::delete_container(paths, name, force, games)` удаляет
каталог; при `force == false` сначала отвязывает игры к `default`, при
`force == true` не трогает профили игр. `File Manager` сначала запускает
`winefile`, а после неудачного выхода
повторяет тот же план с `explorer.exe`. Под кнопками действий есть короткая
строка статуса, а stdout/stderr и ошибки запуска идут в Logs →
`LIVE LOG`.

Блок `LAUNCH DEFAULTS` содержит выпадающий список `Runner` (из `runners/` и
системного `PATH`) и список `X11 Client` (`Auto`, `termux-x11-extra`,
`termux-x11`); выбор сохраняется вместе с параметрами контейнера. В списке
`Runner` сначала идут системные раннеры `hangover-wine`, `glibc-wine` и
`system-wine`, затем установленные версии с подписью архитектуры и подсказкой
Box64, например `hangover-termux-11.23 [aarch64]` (импортированный x86_64-раннер
показывает `[x86_64 -> box64]`), но сохраняется сырое имя раннера. Выпадающие
списки драйверов в кокпите показывают полные версионированные имена, например
`purple-turnip-v26.1.0`. `Launch Desktop`,
`File Manager`, `WineCfg` и `Regedit` берут текущие несохранённые значения
`driver`, `runner`, `DXVK`, `resolution` и `X11 Client` прямо из интерфейса.
Каждый контейнер хранит параметры запуска по умолчанию в
`.tdeck-container.toml`: драйвер, раннер, сборку DXVK, разрешение, пресет Box64
и `default_x11_backend`; они используются для прямого запуска без профиля игры.
Флаги CLI перекрывают эти значения, но не перезаписывают сохранённые по
умолчанию. Контейнеры можно запускать без какого-либо `.exe`. **Drivers & Hub**
может менять контейнер и Wine-раннер выбранной игры, а поле `QUICK TEST` в
**Quick Test & Games** запускает произвольный `.exe` на этом контейнере.

Модальное окно **Remote Hub** перечисляет все встроенные репозитории с
описанием, категорией `Driver`/`Runner`/`DXVK` и кнопкой `Install`, сохраняя
поля для своего `owner/repo` или URL. `Fetch Versions` загружает список релизов
выбранного источника в фоне, селектор `Version / Release` показывает тег и
подходящие ассеты, а `Install Selected Version` ставит закреплённый тег;
установка последнего релиза остаётся. Статус и ошибки идут в Logs
→ `LIVE LOG`.

Настоящему окну нужны Wayland или X11; `--gui` в терминальной сессии намеренно
отклоняется. Сборка по умолчанию включает SDL2, запасной вариант только с
TUI — `--no-default-features`.

## Твики и пресеты

Необязательная таблица `[tweaks]` в профиле игры хранит тюнинг графики, Box64
и Wine. Она обратно совместима: поля помечены `#[serde(default)]`, а таблица не
сериализуется, пока совпадает со значениями по умолчанию, поэтому старые
профили читаются без изменений.

Графика: `tu_debug`, `wsi_present_mode`, `mesa_no_error`,
`gl_version_override`, `glsl_version_override`, `dxvk_hud`, `dxvk_async`,
`dxvk_state_cache`, `dxvk_frame_rate`, `vkd3d_config`, `dpi`,
`offscreen_mode`, `video_memory_mb`, `mouse_warp`.

Box64: `bigblock`, `strongmem`, `safeflags`, `fastnan`, `fastround`,
`x87double`, `wait`, `callret`, `aligned_atomics`, `log`, `nobanner`,
`showsegv`.

Wine: `esync`, `fsync`, `large_address_aware`, `staging_shared_memory`,
`cpu_topology`, `audio_backend`, `pulse_latency_ms`.

Дополнительно есть `dll_overrides`, `services_mode` (`full` или `essential`) и
`perf_preset`. Пресеты: Battery, Balanced, Overdrive, Mobox Extreme, Unity Fix и
Custom; в Advanced Overrides пресеты Battery и Overdrive подписаны как Stability и
Performance, а Custom только запоминает выбор и не трогает значения.

Сгенерированное окружение включает `TU_DEBUG`, `MESA_*`, `DXVK_*`,
`VKD3D_CONFIG`, `WINE_DPI`, `WINE_OFFSCREEN_MODE`, `WINE_VIDEO_MEMORY_MB`,
`WINE_MOUSE_WARP`, `BOX64_*`,
`WINEESYNC`/`WINEFSYNC`/`WINE_LARGE_ADDRESS_AWARE`/`STAGING_SHARED_MEMORY`,
`WINE_CPU_TOPOLOGY`, `WINE_AUDIO_DRIVER`, `PULSE_LATENCY_MSEC` и
`WINEDLLOVERRIDES`. Оно применяется после драйвера и DXVK, но до `[env]`,
поэтому `[env]` по-прежнему побеждает.

Режим сервисов `essential` у контейнера отключает `plugplay`, `spooler` и
`wuauserv`. Версии Windows (10, 11, 7, XP) переписывают `system.reg`. Диски:
`C:` — сам префикс, `D:` → `/sdcard/Download` и `E:` → `/sdcard/Games`
подключаются автоматически при наличии каталогов и могут быть переназначены.
Контейнеры можно клонировать, а переопределения DLL и собственный `[env]`
редактируются в области Containers. Параметры по умолчанию для
контейнера хранятся отдельно от `[tweaks]` игры, в `.tdeck-container.toml`;
прямой запуск контейнера берёт раннер, драйвер, DXVK, разрешение, полную таблицу
твиков и карту `[env]` из этих метаданных. Флаги CLI перекрывают их, но не
перезаписывают сохранённые значения. Экран `t` в TUI (Tweaks)
редактирует все твики игры, переопределения DLL и `[env]` либо сохранённые
значения выбранного контейнера — с теми же пресетами и параметрами, что и в
кокпите.

## Профили игр

Каждая игра — один TOML-файл `games/<id>.toml`. Схема плоская: обязательны
`title` и `executable`, остальное имеет значения по умолчанию. Полный пример с
тюнингом:

```toml
id = "witcher3"
title = "The Witcher 3"
executable = "C:/Games/Witcher3/bin/x64/witcher3.exe"
args = ["-skipIntro"]

container = "witcher"
driver = "system"
dxvk = "2.5.3"
resolution = "1280x720"
runner = "wine"
x11_backend = "auto"
arch = "win64"
working_dir = "C:/Games/Witcher3/bin/x64"
description = "DX12 build with DXVK 2.5.3"

[tweaks]
perf_preset = "balanced"
services_mode = "full"

[tweaks.graphics]
tu_debug = ["noconform", "gmem"]
wsi_present_mode = "mailbox"
mesa_no_error = true
dxvk_hud = ["fps", "gpuload"]
dxvk_frame_rate = 60

[tweaks.box64]
bigblock = 2
strongmem = 1
safeflags = 1
fastnan = true
fastround = true

[tweaks.wine]
esync = true
fsync = true
large_address_aware = true
cpu_topology = "4:4,5,6,7"

[[tweaks.dll_overrides]]
dll = "d3d11"
mode = "n,b"

[env]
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
| `resolution` | нет | `1280x720` | `WIDTHxHEIGHT` для виртуального рабочего стола Wine контейнера |
| `runner` | нет | `wine` | `wine`, `system` или каталог в `runners/` |
| `x11_backend` | нет | `auto` | внешний X11-клиент: `auto`, `termux-x11-extra` или `termux-x11`; используется для авто-запуска из терминала и X11-фолбэка в Wayland |
| `arch` | нет | `win64` | `win64` или `win32` |
| `working_dir` | нет | каталог исполняемого файла | рабочий каталог процесса |
| `description` | нет | нет | произвольная заметка для интерфейса |
| `[env]` | нет | пусто | переменные только для процесса игры; перекрывают всё остальное |
| `[tweaks]` | нет | значения Balanced | тюнинг на игру: графика, Box64, Wine, DLL-переопределения, сервисы и пресет (см. «Твики и пресеты») |

Значение `driver = "system"` допустимо, а блок `[env]` имеет последнее слово.
Создавать и удалять контейнеры, а также сохранять и удалять профили можно прямо
из TUI и кокпита.

## Командная строка

| Команда | Что делает |
|---|---|
| `tdeck` | открывает TUI вне сессии дисплея, кокпит — в Wayland/X11; запуск рабочего стола, утилиты или игры из этого TUI сам запускает Termux:X11 |
| `tdeck --tui` | принудительно терминальный интерфейс |
| `tdeck tui` | напрямую запускает терминальный кокпит (то же, что `--tui`) |
| `tdeck deps [--repair]` | печатает зависимости времени выполнения хоста и при необходимости ставит недостающие пакеты X11/DRM/Vulkan |
| `tdeck --gui` | принудительно кокпит; ошибка, если он не собран или нет живой сессии Wayland/X11 |
| `tdeck --root DIR` | явный корень данных для этого запуска |
| `tdeck run <game-id> [--x11-backend <auto\|termux-x11-extra\|termux-x11>]` | запускает один профиль и передаёт его вывод |
| `tdeck init [--sample]` | создаёт раскладку, контейнер `default` и пример |
| `tdeck clean [--dry-run]` | удаляет тестовый мусор: каждую директорию контейнера, кроме `default`, и каждую игровую профиль чей контейнер не `default` илиMatching test naming (`rt-*`, `rv*`, `wh-*`, `smoke-*`, `test-*`, `fresh-*`, `perf*`); сохраняет `default` контейнер, реальные игры targeting `default` (например, `aio32.toml`/`aio64.toml`) и все загруженные драйверы/DXVK/VKD3D/translators/runners/cache. `--dry-run` списывает без удаления. TUI: Settings → System → "Clean test artifacts" |
| `tdeck import-driver <name> <dir> [--force]` | копирует драйвер, сохраняет его каталоги `lib/` и `lib64/` и генерирует `icd.json` |
| `tdeck driver list` | печатает известные драйверы, включая виртуальный `system` |
| `tdeck driver test <name>` | смоук-тест Vulkan ICD: проверяет `icd.json`, файл библиотеки и `vulkaninfo`; код `0` при успехе, `1` при ошибке |
| `tdeck list` | печатает профили с контейнером, драйвером, DXVK и разрешением |
| `tdeck container list` | печатает все контейнеры с архитектурой, драйвером по умолчанию, раннером, разрешением и числом игр |
| `tdeck container desktop <name> [--runner <name>] [--driver <name>] [--dxvk <name>] [--resolution WxH] [--x11-backend <auto\|termux-x11-extra\|termux-x11>]` | открывает Wine-рабочий стол этого контейнера напрямую, без профиля игры; разрешение определяется автоматически, если не задано |
| `tdeck container exe <name> <exe> [--runner <name>] [--driver <name>] [--dxvk <name>] [--resolution WxH] [--x11-backend <auto\|termux-x11-extra\|termux-x11>]` | запускает произвольный `.exe` без профиля игры на раннере, драйвере и DXVK контейнера |
| `tdeck container tool <name> <winefile\|winecfg\|regedit\|cmd> [--runner <name>] [--driver <name>] [--dxvk <name>] [--resolution WxH] [--x11-backend <auto\|termux-x11-extra\|termux-x11>]` | запускает одну Wine-утилиту в этом контейнере |
| `tdeck container kill <name>` | выполняет `wineserver -k` только для этого префикса |
| `tdeck container create <name> [--arch win64\|win32] [--runner <name>] [--driver <name>]` | создаёт контейнер и записывает его значения по умолчанию |
| `tdeck runners` | печатает псевдонимы `wine`/`proton`, затем объединённое сканирование (`hangover-wine`, `glibc-wine`, `system-wine`, затем установленные записи `runners/<name>`), пригодные для `--runner`, плюс строку `box64 <path>`, если Box64 найден |
| `tdeck hub list` | печатает все источники Remote Hub |
| `tdeck hub versions <id_or_repo>` | печатает до 15 тегов релизов, дату публикации, подходящие ассеты и `(source build)`, если подходящего бинарника нет; также перечисляет источники WinHub (entries listed as tags; `--version <verName>` pins a catalog entry) |
| `tdeck hub install <id_or_repo> [--kind driver\|runner\|dxvk] [--version <tag>] [--asset <name>]` | скачивает и устанавливает источник; без флагов берёт последний релиз, `--version` закрепляет тег, `--asset` выбирает точное имя ассета, а `--kind` нужен для прямого URL и источника вне каталога; `--version <verName>` can pin a WinHub catalog entry |
| `tdeck doctor` | печатает сессию, GUI-бэкенд, счётчики, раздел `system runners` с именами и путями кандидатов, оба X11-клиента, пути инструментов (включая установленный из Hub `runners/box64*/bin/box64`), статус `x11-repo`/`tur-repo`, строки `hint` и `no-pkg`, когда Wine или Box64 нет, строку `vulkaninfo`, строку `shmem` и `/dev/shm`, а также раздел зависимостей времени выполнения (libxcb, libx11, libxshmfence, libdrm, vulkaninfo, termux-x11) |
| `tdeck --version` / `tdeck --help` | версия и полная справка |

`--root` глобальный и работает с любой подкомандой. `--tui` и `--gui`
конфликтуют намеренно. Корень данных также задаётся через `TERMUX_DECK_HOME`.

## Cockpit TUI

`tdeck tui` (и `tdeck` в терминальной сессии) открывает тёмный кокпит из
нескольких панелей с рамками, построенный на `ratatui`. `ClearDebouncer`
очищает терминал при старте (~300 мс) и через 150 мс после последнего
`Event::Resize`, поэтому быстрые resize-последовательности mangowm/Ghostty
(`52x774 → 1742x51 → final`) сбрасывают таймер 150 мс, а дедлайн старта 300 мс
сохраняется; перерисовка идёт на стабилизированном размере:

* **Слева** — дерево навигации по шести представлениям с живыми счётчиками и
  индикаторами выполнения, плюс карточка сводки: вердикт активного драйвера,
  запущенные контейнеры, занятая RAM и прогресс загрузок и задач.
* **В центре** — рабочая область с вкладками: `[1] Launch & Games`,
  `[2] Containers`, `[3] Drivers`, `[4] Settings & Tweaks`, `[5] Remote Hub`,
  `[6] Logs`.
* **Справа** — контекстный инспектор: сведения о контейнере и быстрые действия,
  вердикт `vulkaninfo` выбранного драйвера или выделенный релиз Remote Hub
  и его ассеты.
* **Внизу** — строка состояния в стиле Vim: цветная плашка `NORMAL` / `EDIT` /
  `BUSY`, активная цель (`container · driver · dxvk`) и подсказки по клавишам,
  подстроенные под ширину. На узких экранах она переносится на две строки и
  сокращает подсказки, а не обрезает их.

Раскладка адаптивная: при `>=120` столбцах видны все три панели; при
`105–119` столбцах боковая панель сужается, а инспектор становится полосой
38% под рабочей областью; ниже `105` столбцов (портретные телефоны) боковая
панель скрыта по умолчанию, рабочая область и инспектор складываются стопкой,
и `z` открывает боковую панель как выдвижной ящик. `i` переключает инспектор
между развёрнутым и компактным видом (полоса в 3 строки). Метки вкладок: полные
с 125 столбцов, средние с 82, компактные ниже, всегда сохраняя доступность `[1]`–`[6]`.

Панель вкладок занимает всю ширину терминала; [3] Drivers — локальные драйверы
и тест ICD, [5] Remote Hub — браузер GitHub Releases.

TUI выставляет все настройки GUI прямо на месте: создание, клонирование и
удаление контейнеров с версией Windows, сервисами, отображениями дисков и
параметрами запуска по умолчанию; раннер, драйвер, DXVK, разрешение и
X11-бэкенд для каждого запуска; произвольный `.exe` с Benchmark HUD; импорт
драйверов, их поиск и тест ICD, а также встроенный браузер Remote Hub с кэшем
релизов, выбором версии и прогрессом загрузки; переключатели DXVK HUD,
DXVK/VKD3D, Mesa, дисплея и Box64/Wine; редактор переменных `KEY=VALUE` для
игры и значений контейнера по умолчанию; фильтр уровня логов, прокрутка и
очистка; и живая телеметрия RAM/CPU/GPU/процессов. `K` останавливает весь Wine,
`d` запускает doctor, а `?` открывает оверлей с привязками клавиш.

## Фронтенды и клавиши

TUI доступен всегда. В живой сессии Wayland или X11 `tdeck` открывает кокпит
`imgui`, если бэкенд SDL2 был собран, иначе откатывается к терминальному
кокпиту (с подсказкой о сборке). Без живого дисплея он сразу запускает
`tdeck tui`. Запуск рабочего стола, утилиты или игры из любого фронтенда сам
запускает Termux:X11, если X-сервер не запущен.

Под `mangowm`/Wayland (когда задан `WAYLAND_DISPLAY`) GUI использует
нативный Wayland (`SDL_VIDEODRIVER=wayland`) с `LIBGL_ALWAYS_SOFTWARE=1`
первым, затем `MESA_LOADER_DRIVER_OVERRIDE=zink` и обычные fallback'ы Wayland;
никак не открывает X11-соединение, избегая крашей Xwayland
`X connection to :1 broken`. Когда stdout — терминал, обычная команда `tdeck`
запускает GUI в изолированном `--gui-worker` подпроцессе, а при падении или
ненулевом выходе рабочего процесса записывает статус и автоматически запускает
`tdeck-tui` в том же терминале вместо возврата к оболочке. `--gui` по-прежнему
возвращает ошибку вместо fallback'а; `tdeck tui`/`--tui` всегда рендерят
прямо на текущем PTY терминала без GUI-воркера или активности Termux:X11.

Клавиши терминала:

| Клавиша | Действие |
|---|---|
| `1`..`6` | переключить представление: Launch & Games, Containers, Drivers, Settings & Tweaks,
  Remote Hub, Logs |
| `Tab` / `Shift+Tab` / `0` | цикл фокуса: боковая панель → рабочая область → инспектор |
| `Up` / `k`, `Down` / `j` | движение по активному списку или настройкам |
| `Left` / `h`, `Right` / `l` | изменить выбор или число (`< value >`) |
| `Enter` / `Space` | запустить, открыть или переключить элемент в фокусе |
| `/` | поиск по текущему списку (игры, контейнеры, драйверы) |
| `t` | открыть полный редактор твиков |
| `z` | переключить выдвижную боковую панель (узкая раскладка) |
| `i` | переключить инспектор между развёрнутым и компактным видом (Containers, Settings, Logs или когда инспектор в фокусе) |
| `K` | завершить все процессы Wine |
| `d` | запустить doctor (вне списков драйверов и контейнеров) |
| `b` | переключить Benchmark HUD на представлении Launch |
| `R` | запустить произвольный `.exe` или открыть форму его пути |
| `a` / `e` / `i` / `m` | добавить / изменить / импортировать / переключиться на `[5] Remote Hub` |
| `n` | новый контейнер (Launch и Containers) |
| `f` / `w` / `g` / `c` | File Manager / WineCfg / Regedit / Cmd (Containers) |
| `x` / `X`, `y` / `Y`, `c` / `C` | цикл DXVK / раннера / контейнера |
| `v` / `Enter` | проверить ICD выбранного драйвера (Drivers) |
| `v` / `V` / `Enter` | открыть выбор версии Hub (Hub) |
| `i` | импортировать локальный драйвер (Drivers) / установить последний релиз (Hub) |
| `r` | обновить список драйверов (Drivers) / принудительно обновить релизы (Hub) |
| `H` / `/` | добавить или ввести кастомный источник Hub (Hub) |
| `Delete` / `Backspace` | удалить выбранную игру, контейнер или строку настройки |
| `PageUp` / `PageDown` | прокрутка логов |
| `F5` | запустить выбранную игру |
| `?` / `F1` | оверлей с привязками клавиш |
| `q` / `Esc` | выход; `Esc` сначала закрывает оверлеи и режимы редактирования |

Внутри модального окна `Esc` закрывает его, `Tab` / `Shift+Tab` / `Up` / `Down`
переводят фокус между полями, `Enter` отправляет форму, а `Backspace` или ввод
редактируют значение; `←` / `→` перебирают значения поля выбора. В редакторе
твиков `Up` / `Down` / `Tab` переводят между строками, `PageUp` / `PageDown`
прокручивают, `Enter` сохраняет, `Esc` отменяет. В запросах удаления `y`
подтверждает, а `n` / `Esc` отменяют.

Строка состояния всегда показывает плашку режима (`NORMAL`, `EDIT` при активном
поле или поиске, `BUSY` во время задач), активную цель
(`container · driver · dxvk`) и столько подсказок по клавишам, сколько
помещается; на узких терминалах подсказки исчезают целиком, а не обрезаются.

Кокпит:

| Ввод | Действие |
|---|---|
| заголовок окна | перетащить или свернуть независимое окно |
| `[1]`..`[5]` в верхней панели | показать или скрыть Quick Test & Games, Containers, Drivers & Hub, Advanced Overrides и Logs |
| список раскладок | `Default Cockpit` (области 1–3), `Containers Focus` (2–3) или `Full Tuning` (все пять) |
| `F5` | запустить выбранную игру |
| `Delete` в Quick Test & Games | первый клик взводит `Confirm Delete Game '<title>'`, затем подтверждает; `Cancel` или `Esc` отменяет |
| `Run .exe` в Quick Test & Games | запустить произвольный `.exe` из поля `QUICK TEST` на раннере, драйвере и DXVK выбранного контейнера |
| `Test Vulkan ICD` в Drivers & Hub | смоук-тест ICD выбранного драйвера |
| `KILL ALL WINE` | завершить процессы Wine |
| `Launch Desktop`, `File Manager`, `WineCfg`, `Regedit`, `Cmd`, `Kill Prefix` | видимые кнопки в области Containers |
| `OK` / `Cancel` | применить или отменить модальную форму |
| `Esc` | закрыть модальную форму |

Окна кокпита независимы: их можно двигать и сворачивать, а раскладка не
сохраняется в `imgui.ini`.

## Сессии и режимы дисплея

TermuxDeck ищет живой сокет дисплея в `$XDG_RUNTIME_DIR`, затем в `$PREFIX/tmp`
(в Termux нет `/dev/shm` и нет сессии входа):

* **Wayland** — живой сокет `wayland-*`. Живой X11-дисплей используется, если он
  есть; иначе TermuxDeck запускает `Xwayland` и при неудаче откатывается к
  выбранному клиенту termux-x11. Игра идёт обычным окном, а в Wine передаются и
  `WAYLAND_DISPLAY`, и `DISPLAY`: Wine говорит по X11, поэтому `DISPLAY`
  обязателен.
* **X11** — живой сокет X11. Игра идёт обычным окном на этом дисплее.
  Определение проверяет `DISPLAY`, а если он не задан, сканирует
  `$XDG_RUNTIME_DIR/.X11-unix/X<N>` и автоматически берёт первый живой сокет
  (например, `:0`).
* **Терминал** — при старте живого дисплея нет; только TUI. Запуск рабочего
  стола, утилиты или игры сам запускает выбранный клиент Termux:X11, когда
  живого X11-сервера нет, на дисплее сессии или `:0`, выводит
  Android-активность на передний план, ждёт `$PREFIX/tmp/.X11-unix/X<N>` и
  задаёт `DISPLAY`. Если клиент не установлен, запуск падает с подсказкой об
  установке, а `--gui` отклоняется, потому что ему нужна живая сессия
  Wayland/X11.

### Xwayland DRI3 fallback

Когда выбранный дисплей — Xwayland без поддержки DRI3 или активна
Wayland-сессия (`mangowm`), `tdeck` теперь **принудительно направляет запуск в
Termux:X11 на `:0`**, а не на свободный дисплей вроде `:1`. Если сокет
`$PREFIX/tmp/.X11-unix/X0` не слушается, `termux-x11-extra :0` (предпочтительно)
или `termux-x11 :0` запускается автоматически; существующий Termux:X11 на `:0`
переиспользуется и выводится на передний план, а следующий свободный дисплей
берётся только если сам `:0` занят Xwayland/сервером без DRI3.

В логах: `tdeck: DISPLAY :2 is Xwayland/no DRI3 — forcing Termux:X11 on :0` /
`tdeck: DISPLAY :2 is under a Wayland session — forcing Termux:X11 on :0`.
Android-активность выводится на передний план командой
`am start --user 0 -n com.termux.x11/.MainActivity`. `DISPLAY` выставляется в
`:0`, `LD_PRELOAD` начинается с `$PREFIX/lib/libandroid-shmem.so`,
`LIBGL_DRI3_DISABLE=1` остаётся принудительным. `TDECK_NO_WAYLAND_FALLBACK=1`
оставлен только как отладочный opt-out. Команда `tdeck doctor` сообщает
`display DRI3: missing (Xwayland) — launches will fall back to Termux:X11`,
если активный дисплей — Xwayland без DRI3.

Опт-ин native Wayland: `TDECK_WINE_WAYLAND=native` (или
`TDECK_WAYLAND_MODE=native`) сохраняет `WAYLAND_DISPLAY`, убирает `DISPLAY` и
работает напрямую на Wayland, когда раннер поставляет `winewayland.drv`
(`lib/wine/aarch64-unix/` или `x86_64-unix/`); если раннер его не содержит,
выводится предупреждение и используется обычная маршрутизация.

Проверено вживую: из mangowm/Xwayland `:2` → Termux:X11 `:0`, `tdeck run aio32`
залогировал `DISPLAY :0 ... forcing Termux:X11 on :0`, запустил
`termux-x11-extra :0 -ac`, `session env: DISPLAY=:0`, AIO вывел
`host: D3D11` + `first frame: presented OK`, без `No DRI3 support detected` /
swap-chain ошибок.

Ручная настройка сервера для терминального запуска не нужна:

```bash
tdeck container desktop <name>
```

`X11Backend::Auto` предпочитает `termux-x11-extra`, затем `termux-x11`. Живой
X11-сервер используется как есть; после запуска останавливается только сервер,
который запустил TermuxDeck.

Живой `:N` переиспользуется по всем кандидатам сокета без запуска дубликата:
мёртвые файлы `$PREFIX/tmp/.XN-lock` / `.X11-unix/XN` удаляются перед стартом, а
общий owned `:0` остаётся живым, пока им пользуются другие клиенты или процессы
`tdeck`. Проверено вживую: повторный `termux-x11-extra :0 -ac` больше не падает
с `exit status: 1`.

Если разрешение не задано ни у запуска, ни у контейнера, рабочий стол получает
его автоматически из `wm size`: приоритет `Override size`, затем `Physical
size`, нормализация `max(w,h)xmin(w,h)`, фоллбэк `1600x720`. У профиля игры
`resolution` по умолчанию по-прежнему `1280x720`. Рабочий стол контейнера
запускает `explorer /desktop=TermuxDeck,<resolution>` без лишнего
`explorer.exe` — оболочка рабочего стола сама даёт панель задач и файловый
менеджер, поэтому получается одна чистая виртуальная область без
перекрывающихся legacy-окон `winefile`. Перед запуском TermuxDeck останавливает
предыдущую Wine-сессию этого контейнера (`wineserver -k`, затем `-w`, с
ограниченным fallback на завершение процессов префикса) и ждёт до 15 секунд
выхода других живых процессов `tdeck container desktop <name>`, чтобы повторные
запуски не наслаивали окна. Он наполняет `drive_c/users/<user>/Desktop/` и
`drive_c/users/Public/Desktop/` (а также существующие каталоги рабочих столов
пользователей) CRLF-файлами `.bat` для каждой настроенной игры (с путями
`C:\...` или `Z:\...`) и утилитами `Winecfg.bat`, `Taskmgr.bat`, `CMD.bat`,
`FileManager.bat`, так что иконки на рабочем столе запускают игры и инструменты.
Произвольный `.exe` без профиля проверяется до запуска X11: отсутствующий файл
падает за десятки миллисекунд с `launch error: executable not found: <path>`.
Утилиты контейнера (File Manager, WineCfg, Regedit и Command Prompt) всегда
открываются обычными окнами, никогда внутри виртуального рабочего стола. Для
нового префикса один раз выполняется `wineboot -u`. Шаг `wineboot` ограничен
таймаутом 60 секунд (в актуальных сборках — до 300 с для медленного первого
запуска Box64), поэтому префикс, который не завершает инициализацию, не вешает
лаунчер. Устаревший сокет `$PREFIX/tmp/.X11-unix/X<N>` удаляется перед запуском
клиента Termux:X11. После выхода основного процесса TermuxDeck ждёт
`wineserver -w` до 60 секунд, затем выполняет `wineserver -k`.

Фоновые задачи GUI и TUI защищены `tdeck_core::TaskLock`: воркер держит guard
всё время работы, а `Drop` снимает флаг занятости даже при панике или
отключении фронтенда, поэтому `a background task is already running` не
залипает. После `Kill Prefix` или `KILL ALL WINE` ожидание `wineserver -w`
завершается, как только в префиксе не остаётся процессов, а не блокирует 60
секунд. Снос X11 логируется строкой `stopping the X11 session` и всегда
выполняется после сессии рабочего стола или утилиты. При гашении Wine читается
`.tdeck-last-runner` контейнера, затем `default_runner`, затем `wine`, и
`wineserver -k` запускается именно этим раннером — под Box64, если нужно.

Клиент X11 задаётся флагом `--x11-backend`, затем сохранённым значением:
`x11_backend` профиля игры или `default_x11_backend` контейнера в
`.tdeck-container.toml`; без явного выбора используется `auto`. Он применяется
при авто-запуске из терминала и в X11-фолбэке Wayland. Флаг работает с
`tdeck run`, `tdeck container desktop` и `tdeck container tool`.

Определение можно переопределить для диагностики:

```bash
TERMUX_DECK_SESSION=wayland tdeck
TERMUX_DECK_SESSION=x11 tdeck --gui
TERMUX_DECK_SESSION=terminal tdeck --tui

tdeck run witcher3 --x11-backend termux-x11-extra
tdeck container desktop witcher --x11-backend termux-x11
```

**⚠️ BOX64_DYNAREC_WAIT**: только emit `1` когда твик включен; при отключении entirely избегает крашей/висаний 32-bit Wine titles и DXVK under Hangover/Box64 (проверено живо с AIO Graphics Test, D3D11 через DXVK-Sarek). Не задавайте `wait=0` явно — именно эксплицитный `0` ломает титулы.

## Драйверы

Драйвер — это каталог `drivers/<name>/` с папкой `lib/`, где лежит Vulkan ICD:
Mesa `libvulkan_*.so` либо AdrenoTools-пакет с `meta.json` и `vulkan.*.so`
(например, `vulkan.adreno.so` или `vulkan.purple.so`), вспомогательными `.so`
и обычно библиотеками EGL/GLES. Виртуальный драйвер `system` всегда стоит
первым в списке и запускается без переопределения `VK_ICD_FILENAMES` и
`LD_LIBRARY_PATH`, то есть на Vulkan и Mesa хоста. Импорт собственного
драйвера:

```bash
tdeck import-driver turnip-25 ~/Downloads/turnip
```

Источником может быть корень драйвера (с `lib/`) или сам каталог библиотек.
Каталог `lib64/` источника сохраняется рядом с `lib/`.
TermuxDeck копирует всё дерево в `drivers/turnip-25/lib`, включая `meta.json`
и вспомогательные `.so`, находит Vulkan-библиотеку (сначала Turnip /
Freedreno, затем Adreno / Purple) и пишет `drivers/turnip-25/icd.json` с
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

**Смоук-тест Vulkan ICD.** Проверить драйвер можно без запуска игры. Ядро —
`test_driver_icd`; точки входа — CLI `tdeck driver list` и
`tdeck driver test <name>`, GUI Drivers & Hub → `Test Vulkan ICD` и TUI
`[3] Drivers` + `v` (или `Enter`). Тест читает `icd.json`, проверяет
существование файла из `library_path`, затем запускает `vulkaninfo --summary` с
`VK_ICD_FILENAMES`, `VK_DRIVER_FILES` и `LD_LIBRARY_PATH` этого драйвера.
Виртуальный `system` проверяет Vulkan хоста без приватного ICD. Таймаут — 20 с.
Отчёт показывает флаги ICD/library/vulkaninfo, код выхода, сообщение и вывод.
Если `vulkaninfo` нет, выводится подсказка `pkg install vulkan-tools`.

При запуске и в смоук-тесте ICD в `LD_LIBRARY_PATH` перед `$PREFIX/lib` идут
корень драйвера, `lib`, `lib64`, каталог библиотеки из ICD и все подкаталоги
драйвера с `.so`-файлами, поэтому встроенные зависимости вроде `libdrm.so.2`
находятся раньше системного префикса.

Если Bionic-драйверу нужен версионированный soname, который Termux поставляет
без версии, TermuxDeck создаёт локальную ссылку в каталоге `lib/` драйвера,
например `libdrm.so.2` или `libxcb-dri3.so.0` → соответствующая библиотека из
`$PREFIX/lib`. Для glibc/Linux-container драйверов это пропускается: им нужен
glibc-runtime, который Bionic `vulkaninfo` загрузить не может.

### Драйверы AdrenoTools `.adpkg`

Пакет `.adpkg` (`meta.json` + `vulkan.<name>.so`) — это вендорный драйвер, а не
обычный ICD Khronos: его точки входа Vulkan — локальные символы, а
`/system/lib64/libnativewindow.so` подтягивает `libbinder_ndk.so`, который
процесс Termux не может разрешить. Поэтому при первой подготовке такого
драйвера TermuxDeck собирает небольшую обёртку ICD системным компилятором:

* `runtime/lib/libtdeck_adpkg_icd.so` экспортирует `vk_icdGetInstanceProcAddr`,
  читает таблицу символов ELF драйвера, чтобы найти настоящую точку входа, и
  заодно экспортирует шесть функций `AHardwareBuffer_*` как псевдоним
  `libnativewindow.so`;
* обёртка ICD теперь также поддерживает stripped Android Vulkan HAL drivers,
  экспортирующие только `HMI` (`hw_module_t` → `open("vk0")` → `hwvulkan_device_t`
  GetInstanceProcAddr/CreateInstance), дополнительно к entrypoints из ELF symtab,
  и добавляет `/vendor/lib64` когда присутствует;
* `drivers/<name>/adpkg-icd.json` и `icd.json` указывают на обёртку;
* запуски и `tdeck driver test` выставляют `TDECK_ADPKG_PATH`, добавляют
  `runtime/lib` в начало `LD_LIBRARY_PATH` и оставляют `$PREFIX/lib` в конце.

Благодаря этому `purple-turnip` и `.adpkg`-архивы K11MCH1 проходят
`vulkaninfo --summary` и загружаются под `hangover-wine` без root и proot.
Kimchi/K11MCH1, WinNative, Banners-Turnip, whitebelyash and StevenMXZ AdrenoTools zips
all pass `tdeck driver test`.
Нужны `clang`/`cc`; обёртка кэшируется и пересобирается только при изменении
встроенного в неё исходника.

### Нативные Mesa и библиотеки Termux

Termux поставляет `libxcb-dri3.so` с SONAME без версии, тогда как сборки Mesa
под Bionic запрашивают `libxcb-dri3.so.0`. `tdeck deps --repair` ставит
недостающие пакеты X11/DRM, а `runtime/lib` получает версионированные псевдонимы
(`libxcb-dri3.so.0`, `libdrm.so.2`, `libxshmfence.so.1`, …), поэтому драйвер
Mesa под Bionic загружается без записи в `$PREFIX/lib`.

Архивы `termux-desktop` Mesa/Freedreno в части релизов собраны под glibc. Их
намеренно распознают и пропускают: `tdeck driver test` в этом случае проверяет
системный ICD `mesa-vulkan-icd-freedreno` и пишет об этом в вердикте — вместо
ложного успеха для библиотеки, которую Bionic загрузить не может.

## Раннеры

Поле `runner` выбирает способ вызова Wine. `tdeck runners` сначала печатает
псевдонимы `wine`/`proton` из `PATH`, затем объединённое сканирование:
`hangover-wine`, `glibc-wine` и `system-wine`, затем установленные записи
`runners/`.

* `hangover-wine`, `glibc-wine`, `system-wine` — готовые системные раннеры,
  найденные в префиксе Termux; выбираются по имени.
* `wine` или `system` — сначала системный Wine: `wine` и `wineserver` из `PATH`.
  Если его нет, TermuxDeck детерминированно берёт первый подходящий
  установленный каталог в `runners/`, а не жёстко заданное имя. Если не найдено
  ничего, запуск завершается понятной ошибкой с подсказкой скачать раннер из
  Remote Hub, например `tdeck hub install hangover-termux`.
* `--runner proton` (или `system-proton`) — ищет launcher `proton` в `PATH` и
  берёт его Wine из `files/bin` или `dist/bin`.
* любое другое имя — каталог `runners/<name>/`. TermuxDeck ищет `bin/wine`,
  `bin/wine64`, `files/bin/wine`, `files/bin/wine64`, `wine` или `wine64`, а
  также соответствующий `wineserver`.

Downloaded Winlator Wine/Proton runners can be x86-64 ELF (run under Box64) or
glibc-linked; `runners::elf_interpreter` auto-wraps glibc binaries with
`$PREFIX/glibc/lib/ld-linux-aarch64.so.1 --inhibit-cache --library-path ...`.
Note a fresh x86-64 Wine prefix's first `wineboot -u` under Box64 can take 1–2
minutes.

Системные раннеры находятся автоматически, без ручного симлинка. `auto_discover`
и `doctor` сканируют `<PREFIX>/opt/hangover-wine/bin/hangover-wine`,
`<PREFIX>/bin/hangover-wine`, `<PREFIX>/glibc/bin/wine` и `<PREFIX>/bin/wine`
(или `wine64`, если `wine` нет) и регистрируют найденное как `hangover-wine`,
`glibc-wine` и `system-wine` (подписи `system hangover-wine` и т.п.) вместе с
`wineserver` рядом или `$PREFIX/bin/wineserver`. `resolve` понимает эти имена,
а `tdeck runners` (объединённое сканирование), `tdeck doctor` (раздел
`system runners`) и оба фронтенда их показывают.

Для прямого запуска контейнера приоритет такой: флаг CLI `--runner` перекрывает
`default_runner` из `.tdeck-container.toml` контейнера, а тот перекрывает `wine`.
Флаги `--driver`, `--dxvk`, `--resolution` и `--x11-backend` перекрывают
значения контейнера по умолчанию; `--dxvk none` отключает сохранённую сборку
DXVK. Значения по умолчанию: драйвер `system`, раннер `wine`, DXVK выключен;
разрешение определяется автоматически по рабочему столу (фоллбэк `1600x720`).
Для гашения Wine приоритет другой: сначала `.tdeck-last-runner` в каталоге
контейнера, затем `default_runner`, затем `wine`.

Импортированное дерево раннера сохраняет полную раскладку (`bin/`,
`lib/wine/aarch64-windows/`, `lib/wine/i386-windows/`, `share/wine/` и файлы
FEX), а при запуске выставляет `WINEDLLPATH` и добавляет каталоги `lib`/`lib64`
раннера в начало `LD_LIBRARY_PATH`, не теряя пути драйвера.

TermuxDeck читает ELF-заголовки `wine` и `wineserver` и смотрит поле
`e_machine`: `0x3E` — x86_64, `0x03` — x86, `0xB7` — aarch64. Если хотя бы
один из этих бинарников собран под x86 или x86_64, нужен Box64. Поиск идёт по
`runners/box64*/bin/box64` (каталоги сортируются, поэтому выбор стабилен), затем
по `$PREFIX/bin/box64`. Если Box64 нет, запуск останавливается до спавна с
ошибкой:
`x86_64 Wine runner requires Box64. Install 'box64' from Remote Hub first`.
`tdeck doctor` видит установленный из Hub Box64 в `runners/box64*/bin/box64` и
не пишет ложную подсказку `pkg install box64`; `tdeck runners` печатает его
строкой `box64 <path>`. Лог запуска добавляет подсказку
`pkg install tur-repo && pkg install box64`;
установленный `$PREFIX/bin/box64` автоматически регистрируется как
`runners/box64-system/bin/box64`.
Когда Box64 нужен, через него запускаются оба бинарника: `box64 wine ...` и
`box64 wineserver -k`. Native aarch64 Wine (например, Hangover) запускается
напрямую и не оборачивается в Box64, даже если тот установлен.

`KILL ALL WINE`, `Kill Prefix` и `tdeck container kill <name>` читают
`.tdeck-last-runner` контейнера первым, затем `default_runner`, затем `wine`, и
запускают `wineserver -k` именно этого раннера — под `box64`, если раннер
x86_64, — а затем добивают через SIGKILL остатки процессов Wine в префиксе и на
хосте. Дополнительный проход по командной строке ловит дочерние процессы Wine,
у которых `WINEPREFIX` не читается. Запуск игры и ad-hoc `.exe` тоже записывают
свой раннер в `.tdeck-last-runner`. Системный `wineserver` из `PATH` для этого
не нужен, поэтому ошибка `N"

Downloaded Winlator Wine/Proton runners can live in `bin/`, `files/bin/` or `dist/bin/` layouts. The `resolve_named` function finds `bin/wine`, `bin/wine64`, `files/bin/wine*`, `dist/bin/wine*` and matching `wineserver`s.

x86/x86_64 ELF runners are auto-wrapped by Box64; glibc-linked ELF runners are auto-wrapped with $PREFIX/glibc/lib/ld-linux-aarch64.so.1 --inhibit-cache --library-path ...; aarch64/arm64ec runners run directly.

Before launch, `ensure_syswow64_builtins` links a runner's `lib/wine/i386-windows` builtins into the prefix `syswow64` when missing (preserving DXVK/injected DLLs), which is what makes 32-bit apps work under x86_64 Wine/Proton runners.

Fresh prefix bootstrap: launching a profile whose executable lives inside the un-bootstrapped prefix (`C:/windows/system32/cmd.exe`) now runs `wineboot -u` first (timeout 300 s; slow Box64 first boot is normal), then re-checks the executable. `wineboot` command construction preserves Box64/glibc-loader/wrapper chains and `hangover-wine`-style launchers. Cleanup (`wineserver -k/-w`) uses the same wrapped/glibc-loader command.

Winlator `Proton`/`GE-Proton`/`Wine` runners are invoked directly via their `bin/wine` (`files/bin/wine`/`dist/bin/wine`), with `WINEDLLPATH`/`LD_LIBRARY_PATH`/`BOX64_LD_LIBRARY_PATH` pointing at the runner tree.

Live-tested builds (concise): hangover-termux 9.22, system hangover-wine 11.16, Banner Wine 10/9.20 x86_64, StevenMXZ Wine 9.20 x86_64 + arm64ec, Banner Proton 11.0-3 x86_64/arm64ec, GE-Proton 11.0-14 x86_64/arm64ec, StevenMXZ Proton 9 x86_64. All boot and pass `wine cmd /c ver` (`Windows 10.0.19043/19045`); x86_64 Wine/Proton reach AIO D3D11 (`host: D3D11` + `first frame: presented OK`). Arm64ec Wine/Proton pass `cmd /c ver`, but their GUI/X11 startup in the runner currently fails (`wineserver crashed` / `CreateWindow FAILED`) — note this as an upstream arm64ec Wine/FEX runtime limitation, while launcher/translator wiring is fixed.

o such file or directory (os error 2)` больше не появляется.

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
2. `VK_ICD_FILENAMES` / `VK_DRIVER_FILES` / `LD_LIBRARY_PATH` драйвера, а
   также `WINEDLLPATH` и каталоги библиотек дерева раннера;
3. `WINEDLLOVERRIDES`, если выбран DXVK;
4. переменные из `[tweaks]` профиля — графика, Box64, Wine и переопределения
   DLL; переопределения DLL дополняют список DXVK;
5. блок `[env]` профиля, который перекрывает всё перечисленное, кроме
   принудительных temp-переменных и `LIBGL_DRI3_DISABLE`.
Container `default_env` selector keys:
- `TDECK_VKD3D` — injects `d3d12.dll` into the prefix before launch
- `TDECK_D7VK` — injects `ddraw.dll` into the prefix before launch
- `TDECK_TRANSLATOR` — can be `wowbox64`, `fexcore`, a component name, or `none`;
  injects translator DLLs (and FEXCore `.so` into `.tdeck-translator`) into the prefix
  before launch; `fexcore` prefers the installed FEXCore component containing
  `aarch64-unix/*.so` and adds `<container>/.tdeck-translator` to `LD_LIBRARY_PATH`

Additionally, `runtime/lib` now also provides versioned aliases
`libfreetype.so.6`, `libX11.so.6`, `libXext.so.6`, `libandroid-sysvshm.so`
(in addition to XCB/DRM etc.) and is prepended to `LD_LIBRARY_PATH` for every launch.
`WINEDLLOVERRIDES` (`d3d12=n,b`, `d3d12core=n,b`, `ddraw=n,b`)
is applied per the standard DXVK override scheme.

TUI Settings → Container rows **VKD3D** and **Translator** control these values.

Среда выполнения повторяет схему mobox и xow64-wine: Wine и Box64 получают
самодостаточное окружение вместо окружения хоста. `BOX64_PATH` указывает на
каталог `bin` с Wine, а `BOX64_LD_LIBRARY_PATH` ставит `lib/wine/x86_64-unix`
и `lib/wine/i386-unix` раннера перед его `lib`/`lib64`. Без этих unix-каталогов
x86_64-сборка Wine под Box64 падает с `could not load ntdll.so`. Выставлен
`BOX64_MMAP32=1`, остальные значения `BOX64_*` по умолчанию не засоряют лог
отладочным выводом. Сессия получает `TMPDIR`, `TEMP`, `TMP` и `XDG_RUNTIME_DIR`
в `$PREFIX/tmp`, `DISPLAY` для обнаруженной сессии X11/Wayland (не задан в
терминальной сессии), `LIBGL_DRI3_DISABLE=1` и `LD_PRELOAD`, который всегда
начинается с `$PREFIX/lib/libandroid-shmem.so`, даже если файла нет;
унаследованные и игровые preload-записи идут следом, без дублей.
Драйвер отдаёт свои пути Vulkan и GL, а набор Zink
(`MESA_LOADER_DRIVER_OVERRIDE`, `GALLIUM_DRIVER`, `ZINK_DESCRIPTORS`,
`TU_DEBUG`, `MESA_VK_WSI_PRESENT_MODE`) применяется только к драйверам
Turnip/KGSL и никогда к виртуальному `system`.

```bash
# Box64 + Wine
BOX64_PATH="<wine-bin>"
BOX64_LD_LIBRARY_PATH="<runner>/lib/wine/x86_64-unix:<runner>/lib/wine/i386-unix:<runner>/lib:<runner>/lib64"
BOX64_MMAP32=1
# other BOX64_* defaults keep box64 quiet

# session
TMPDIR="$PREFIX/tmp"
TEMP="$PREFIX/tmp"
TMP="$PREFIX/tmp"
XDG_RUNTIME_DIR="$PREFIX/tmp"
DISPLAY=:0
LIBGL_DRI3_DISABLE=1
LD_PRELOAD="$PREFIX/lib/libandroid-shmem.so"

# driver (Turnip/KGSL)
VK_ICD_FILENAMES="<driver>/icd.json"
VK_DRIVER_FILES="<driver>/icd.json"
LD_LIBRARY_PATH="<driver>/lib:<runner>/lib:<runner>/lib64"
LIBGL_DRIVERS_PATH="<driver>/lib"
MESA_LOADER_DRIVER_OVERRIDE=zink
GALLIUM_DRIVER=zink
ZINK_DESCRIPTORS=lazy
TU_DEBUG=noconform
MESA_VK_WSI_PRESENT_MODE=mailbox
```

**Prefix template cache.** After a fresh successful `wineboot -u`, `tdeck`
snapshots a bootstrapped prefix template under
`<root>/cache/prefix-templates/<key>/` (registry files + regular files under
`drive_c/windows`, skipping symlinks/`.tdeck-*`); new unbootstrapped prefixes
restore from the cache (hardlink when supported, copy fallback; existing
injected/DXVK DLLs preserved) and skip `wineboot`. `wineboot` env now disables
`mscoree` + `mshtml` via `WINEDLLOVERRIDES` (`mscoree=d;mshtml=d`). Hardlink
safety: injected/copied DLL replacements use unlink-before-copy
(`copy_file_replacing`).

Integration test isolation. Tests in `crates/tdeck-core/tests/` isolate tempdirs
under `$PREFIX/tmp` with prefix `tdeck-test-`.

Свежий префикс создаётся через `wineboot` с
`WINEDLLOVERRIDES=winegstreamer=disabled,mscoree=disabled`.

Порядок приоритета: драйвер → DXVK → сгенерированные твики → `[env]`. После
`[env]` принудительно выставляются `TMPDIR`, `TEMP`, `TMP`, `XDG_RUNTIME_DIR` и
`LIBGL_DRI3_DISABLE=1`, поэтому `[env]` не может их переопределить; `LD_PRELOAD`
всегда начинается с шима, а `[env]` может добавить свои preload-записи после
него. Во всём остальном `[env]` по-прежнему побеждает. Имена переменных —
ASCII-буквы, цифры, `_` или `.`.

## Раскладка данных

Всё живёт в одном корне: по умолчанию `~/.local/share/termux-deck`,
переопределяется через `--root DIR` или `TERMUX_DECK_HOME`. Корень и все его
подкаталоги создаются автоматически при первом запуске.

```text
~/.local/share/termux-deck/
├── drivers/<name>/lib/*.so + icd.json
├── runtime/lib/               # private ICD wrapper + versioned soname aliases
├── runners/<name>/            # Wine, Proton-GE, Box64, FEX-Emu
├── dxvk/<name>/x64/ + x32/    # DXVK / VKD3D DLLs
├── containers/<name>/         # a full WINEPREFIX
├── games/<id>.toml            # one profile per game
├── cache/                     # downloads and extracted archives
├── hub.toml                   # Remote Hub catalogue
└── logs/
```

`cache/` хранит скачанные и распакованные архивы, а `hub.toml` — каталог
источников Remote Hub.

Каждый контейнер — это полный `WINEPREFIX` с `dosdevices/c: -> ../drive_c` и
`dosdevices/z: -> /`. Именно отображение `z:` позволяет Wine стартовать с
рабочим каталогом под `/data/data/...` и не писать
`could not open working directory L"unix\data\..."`. Старые префиксы чинятся при
следующем запуске или плане.

Загрузочные шимы и обёртка ICD для AdrenoTools лежат в `runtime/lib`; в
`$PREFIX/lib` ничего не устанавливается.

## Устранение неполадок

* **Wayland/Xwayland (`mangowm`) `No DRI3 support detected` / `D3D11CreateDevice:
  Failed to create swap chain`** — GUI теперь использует нативный Wayland
  (`SDL_VIDEODRIVER=wayland`) с `LIBGL_ALWAYS_SOFTWARE=1` первым, затем
  `MESA_LOADER_DRIVER_OVERRIDE=zink` fallback; X11-соединение не открывается,
  избегая крашей Xwayland `X connection to :1 broken`. Когда stdout — терминал,
  обычная команда `tdeck` запускает GUI в изолированном `--gui-worker`
  подпроцессе, а при падении или ненулевом выходе рабочего процесса (например,
  signal 11, ошибка инициализации GL/Wayland) записывает статус и автоматически
  запускает `tdeck-tui` в том же терминале вместо возврата к оболочке. `--gui`
  по-прежнему возвращает ошибку вместо fallback'а; `tdeck tui`/`--tui` всегда
  рендерят прямо на текущем PTY терминала без GUI-воркера или активности
  Termux:X11. Проверьте `tdeck doctor` на строку `display DRI3: missing`;
  отключить fallback можно через `TDECK_NO_WAYLAND_FALLBACK=1`; native Wayland
  включается через `TDECK_WINE_WAYLAND=native`, если у раннера есть
  `winewayland.drv`.
* **TUI smearing in Ghostty/Wayland after startup/resize** — fixed by debounced
  `terminal.clear()`: 300 ms after startup and 150 ms after the last
  `Event::Resize`, before redrawing.
* **Old test containers/games cluttering the deck root** — run `tdeck clean --dry-run`
  then `tdeck clean` to remove test containers/games while preserving `default`
  container and real user games targeting `default`.
* **`native GUI not compiled in`** — пересоберите с настройками по умолчанию
  (`cargo build --release`). Если вы собирали с `--no-default-features`, это
  ожидаемо; для кокпита нужен SDL2.
* **`--gui needs a live Wayland or X11 session`** — в терминальной сессии кокпит
  намеренно не открывается. Используйте TUI или запускайте из живой сессии
  Wayland/X11.
* **`driver '<name>' not found`** — импортируйте драйвер через
  `tdeck import-driver` или укажите `driver = "system"`. `tdeck list` показывает
  компоненты каждого профиля.
* **`vulkaninfo not found` или провал теста драйвера** — установите
  `pkg install vulkan-tools` и повторите `tdeck driver test <name>`. Если
  `tdeck driver test system` проходит, а приватный драйвер нет, проблема в его
  `icd.json` или библиотеке.
* **`libxcb-dri3.so.0` не найдена при тесте драйвера Turnip** — Termux поставляет
  библиотеку без версии. Запустите `tdeck deps --repair`: он ставит пакеты
  X11/DRM и создаёт версионированные псевдонимы в `runtime/lib`.
* **Ошибка verneed `libbinder_ndk.so` / `libnativewindow.so` из `.adpkg`** —
  импортируйте драйвер заново или выполните `tdeck driver test <name>`.
  TermuxDeck пересобирает обёртку AdrenoTools по требованию; если её нет,
  установите `clang`.
* **Mesa-архив `termux-desktop` сообщает о фоллбэке на glibc** — этот релиз
  собран под glibc. Установите `mesa-vulkan-icd-freedreno` и `vulkan-tools`;
  вердикт теста назовёт нативный драйвер Turnip, который был проверен.
* **Системный Wine не виден** — `tdeck doctor` сканирует
  `<PREFIX>/opt/hangover-wine/bin/hangover-wine`, `<PREFIX>/bin/hangover-wine`,
  `<PREFIX>/glibc/bin/wine` и `<PREFIX>/bin/wine` (или `wine64`) и регистрирует
  `hangover-wine`, `glibc-wine`, `system-wine`; ручной симлинк не нужен. Раздел
  `system runners` в `tdeck doctor` показывает имена и пути кандидатов.
* **Загрузка из Remote Hub не работает** — установите `curl`, `tar`, `unzip`,
  `zstd`, `xz` и `binutils`, проверьте сеть и синтаксис `hub.toml`;
  `tdeck doctor` покажет, какие инструменты видны.
* **amd64/amd64-wow64 Wine падает с `Syntax error: word unexpected (expecting ")")`** —
  это значит, что нет Box64. Установите `box64` из Remote Hub или убедитесь, что
  существует `runners/box64*/bin/box64` либо `$PREFIX/bin/box64`. TermuxDeck
  останавливает такой запуск до спавна с подсказкой
  `x86_64 Wine runner requires Box64. Install 'box64' from Remote Hub first`.
* **Авто-обнаружение ничего не находит** — проверьте корни сканирования,
  положите распакованный драйвер с `lib/libvulkan_*.so` или AdrenoTools
  `meta.json` + `vulkan.*.so` в один из них или импортируйте его по пути через
  кокпит.
* **Твики не применяются** — `[env]` перекрывает сгенерированные переменные.
  Уберите конфликтующий ключ из `[env]` или задайте нужное значение там.
* **Смена сервисов не влияет на запущенную игру** — режим `full` или
  `essential` применяется только к новым запускам.
* **Диски `D:` и `E:` не появились** — они подключаются автоматически только
  при существующих `/sdcard/Download` и `/sdcard/Games`; добавьте карту вручную
  в области Containers.
* **Прямой запуск контейнера не открывает окно** — `Launch Desktop` и
  остальные инструменты требуют рабочего раннера Wine; из терминала они сами
  запускают Termux:X11.
* **Произвольный `.exe` падает с `executable not found`** — путь не существует
  или задан неверно. Абсолютные пути хоста вроде `/sdcard/Download/game.exe`
  передаются Wine, `C:/...` отображается в `drive_c` контейнера, относительные
  пути присоединяются к текущему каталогу. Проверка идёт до запуска X11, поэтому
  отсутствующий файл падает за десятки миллисекунд.
* **Прямой запуск из CLI** — `tdeck container desktop` и `tdeck container tool`
  работают через `container_runner`; из терминала они сами запускают выбранный
  клиент Termux:X11, живой X11-сервер используют как есть, а без установленного
  клиента падают с подсказкой об установке.
  Рабочий стол запускает `explorer /desktop=TermuxDeck,<resolution>` (без
  лишнего `explorer.exe`); утилиты открываются обычными окнами, затем идёт
  ожидание `wineserver -w` до 60 секунд и `wineserver -k`. Экран `Not connected`
  обычно означает, что клиент и сервер X11 разошлись по `$PREFIX/tmp` или
  Android-активность не запущена.
* **`--runner` не находится** — имя должно разрешаться; `tdeck runners` печатает
  доступные. Для `wine`/`system` TermuxDeck берёт системный `wine` из `PATH`,
  затем первый подходящий установленный каталог в `runners/`; если нет ни того,
  ни другого, запуск падает до старта с подсказкой установить раннер из Remote
  Hub, например `tdeck hub install hangover-termux`. Отсутствующий именованный
  раннер завершает запуск ошибкой.
* **`tdeck container kill <name>` не трогает другие контейнеры** — он выполняет
  `wineserver -k` только в пределах `WINEPREFIX` этого контейнера.
* **Свежий контейнер пуст** — в нём нет игр и настройки реестра; это
  ожидаемо для нового префикса.
* **`Kill Prefix` не трогает другие контейнеры** — `wineserver -k`
  выполняется только в пределах `WINEPREFIX` этого контейнера.
* **Прямой запуск берёт не те параметры** — если драйвер по умолчанию не
  задан, используется `system`; без DXVK по умолчанию он выключен; разрешение
  определяется автоматически по `wm size` (фоллбэк `1600x720`), пресет —
  `Balanced`, клиент X11 — `auto`.
* **Неожиданное разрешение рабочего стола** — оно берётся из `wm size`
  (приоритет `Override size`, затем `Physical size`, фоллбэк `1600x720`);
  задайте `--resolution` или разрешение контейнера/профиля явно.
* **`File Manager` не открылся** — сначала запускается `winefile`; если он
  завершился неудачно, TermuxDeck повторяет тот же план с `explorer.exe`.
* **X11-клиент не найден или не стартует** — `tdeck doctor` показывает
  `x11 extra` и `x11 standard` (`found: <path>` или `not found`). Стандартный
  клиент ставится через `pkg install termux-x11-nightly`; Extra — отдельный APK и
  сопутствующий пакет из его релиза. Если выбран конкретный отсутствующий
  клиент, запуск падает до спавна с понятной ошибкой; `auto` выбирает
  установленный. Выберите другой `--x11-backend` или установите соответствующий
  клиент, затем проверьте, что `$PREFIX/tmp` доступен для записи, и какой
  каталог времени выполнения видит `tdeck doctor`.
* **Вывод запуска потерялся** — stdout/stderr и ошибки прямых запусков из
  кокпита идут в Logs → `LIVE LOG`, а вкладка `[5] Logs` в TUI
  остаётся панелью прогресса.
* **Чёрное окно или падение внутри Wine** — попробуйте другой драйвер, меньшее
  `resolution` или задайте `WINEDEBUG=+d3d` в `[env]`. Принудительно задайте
  сессию через `TERMUX_DECK_SESSION`, чтобы исключить проблемы определения.
* **Повторяющиеся строки `_r_debug not found in ld.so`** — это шум линкера
  Bionic; лаунчер отфильтровывает их до попадания в лог TUI или кокпита.
* **Телеметрия пустая** — на части ядер нет нужных файлов `/proc` и `/sys`;
  чтение идёт без root и по лучшему усилию, остальной кокпит работает.
* **Ошибки профилей** — `tdeck list` и `tdeck doctor` печатают файл и ошибку
  разбора; они завершаются с кодом `2`, если какой-то профиль невалиден.
* **Wine cannot find the FreeType font library** или `winex11.drv` load failures → run `tdeck deps --repair` (runtime/lib aliases now include `libfreetype.so.6`, `libX11.so.6`, `libXext.so.6`, `libandroid-sysvshm.so`).
* **Fresh prefix `game executable not found` for `C:/windows/system32/cmd.exe`** → now supported (prefix bootstraps first); first `wineboot -u` on Box64/x86_64/Proton runners can take 1–5 minutes (timeout is 300 s).
* **32-bit app failing `could not load kernel32.dll (c0000135)` under x86_64 Wine/Proton** → `syswow64` builtins are now linked automatically; on a very old prefix re-run launch.
* **arm64ec Wine/Proton: `cmd /c ver` works but GUI apps may hit `CreateWindow FAILED` / `wineserver crashed`** — upstream arm64ec Wine/FEX/WOWBox64 runtime limitation; x86_64 runners or native Hangover are the workaround.
* **TDECK_TRANSLATOR=wowbox64|fexcore** is the translator selector (already documented in prior commit — extend with `.so` preference note).
* **Wine/Proton `.wcp` runner `could not load kernel32.dll` или виснет при первом запуске** — дайте свежему префиксу завершиться `wineboot -u` (slow under Box64) and avoid sharing a prefix bootstrapped by a different Wine build; for 32-bit titles/DXVK ensure `BOX64_DYNAREC_WAIT` is not `0` and `services_mode = "full"`.

## Планы и TODO

Обзор бэклога охватывает функции парности Winlator/ExaGear/DroidDeck/GameHub: профили и обмен конфигами, графика, пейсинг и обратная совместимость, автоматизация зависимостей, диагностика и эргономика — без учётных данных магазина. Смотрите [TODO.md](TODO.md).

## Лицензия

MIT. См. [LICENSE](LICENSE).
