# Сборка SoundCloud Downloader на Rust

Приложение переписано с Node.js + C#-обёртки на **Rust + Tauri v2**.
Окно — нативное, интерфейс остался тем же (папка `resources\app\public`),
но бэкенд теперь целиком на Rust: HTTP-сервер, очередь загрузок и работа
с проводником.

## Что нужно один раз поставить

Сборка идёт на **GNU-тулчейне** (MSVC не требуется), поэтому ничего
устанавливать в систему не нужно — всё лежит портативно.

| Что | Куда | Зачем |
|---|---|---|
| rustup + `stable-x86_64-pc-windows-gnu` | `C:\scd-tc\rustup-home` | компилятор Rust |
| MinGW-w64 (winlibs, UCRT) | `C:\scd-tc\mingw64` | линкер, `windres`, `dlltool` |

> ⚠️ Оба пути **обязательно без пробелов**: GNU `ld` и `windres` ломаются,
> если в пути встречается пробел. Поэтому исходники проекта собираются через
> junction `C:\scd` → папка проекта (создаётся скриптом автоматически).

## Сборка

```powershell
powershell -ExecutionPolicy Bypass -File rust\build.ps1 -Release
```

Скрипт сам:
1. создаёт junction `C:\scd`, если его нет;
2. выставляет `RUSTUP_HOME`, `CARGO_HOME`, `TMP` и `PATH`;
3. запускает `cargo build --release`;
4. копирует готовый `soundcloud-downloader.exe` в корень как
   `SoundCloud Downloader.exe`.

Первый запуск скачивает зависимости (нужен интернет) и занимает ~5 минут,
последующие сборки — секунды.

## Раскладка готового приложения

```
SoundCloud Downloader\
  SoundCloud Downloader.exe     <- Rust + Tauri (это приложение)
  resources\app\public\…        <- интерфейс (HTML/CSS/JS)
  resources\app\vendor\python\… <- Python + yt-dlp (движок скачивания)
  resources\app\bin\ffmpeg\…    <- ffmpeg
  data\settings.json            <- настройки
  downloads\                    <- музыка
```

## Почему yt-dlp остался

`yt-dlp` — единственный практичный способ качать с SoundCloud/YouTube
(подписи, форматы, HLS, обложки). Он запускается как дочерний процесс
из Rust и получает прогресс по строкам вывода. Клиент SoundCloud,
поиск, Spotify-метаданные и очередь загрузок — уже на Rust.

## Отладка

```powershell
# запуск с логами в консоль
$env:SCD_BASE_DIR = (Get-Location).Path
.\rust\target\release\soundcloud-downloader.exe
```

Логи загрузок: `data\logs\<id>.log` (удаляются после успешной загрузки).
