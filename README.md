# SoundCloud Downloader

Скачивание треков из **SoundCloud**, **YouTube** и **Spotify** в MP3 с обложками —
нативное приложение для Windows на **Rust + Tauri v2**.

![Скриншот](screenshot.png)

## Возможности

- **Три источника** с собственным оформлением: SoundCloud (оранжевый),
  YouTube (красный), Spotify (зелёный).
- **Быстрые действия под каждый источник**
  - SoundCloud: мои лайки / плейлисты / профиль;
  - YouTube: вставить ссылку / мой профиль / мои плейлисты;
  - Spotify: мои лайки / вставить ссылку / профиль / плейлисты.
- **Нативные кнопки проводника**: «Открыть папку загрузок» и иконка папки у
  трека (открывает папку и выделяет файл через Win32 `SHOpenFolderAndSelectItems`).
- Очередь загрузок, прогресс, отмена и повтор через события SSE.
- Обложки вшиваются в MP3, сохраняется обложка плейлиста, нумерация треков.
- Настройки, история и профили сохраняются локально.

## Скачать готовое приложение

Готовый портативный архив лежит в разделе **Releases** этого репозитория
(`SoundCloud-Downloader-2.0-windows-x64.zip`). Распакуйте и запустите
`SoundCloud Downloader.exe` — установка не нужна.

## Подключение аккаунтов

- **SoundCloud** — войдите на soundcloud.com и нажмите браузер в окне входа
  (лучше Firefox), либо вставьте cookie `oauth_token`.
- **Spotify** — войдите на open.spotify.com в Firefox и нажмите **Firefox** в
  окне подключения. Firefox подходит и из Microsoft Store: приложение находит
  его профиль автоматически. Chrome и Edge могут защищать cookie новым
  шифрованием — тогда используйте вкладку «Вставить cookie» и скопируйте
  `sp_dc` из DevTools (Application → Cookies) или заголовок `Cookie` целиком.
  Команда `copy(document.cookie)` для Spotify не подойдёт: `sp_dc` помечена
  как HttpOnly и в `document.cookie` не попадает.
- Spotify не работает в некоторых регионах (например, в России). В этом случае
  включите VPN: приложение использует системный прокси Windows, поэтому
  достаточно, чтобы VPN был включён для всей системы.

## Как это устроено

| Слой | Технология |
|---|---|
| Окно | [Tauri v2](https://tauri.app/) (WebView2) |
| Бэкенд | Rust: HTTP-сервер (`axum`), очередь загрузок, работа с файлами |
| Интерфейс | HTML/CSS/JS в `resources/app/public` |
| Движок скачивания | встроенный [yt-dlp](https://github.com/yt-dlp/yt-dlp) |
| Кодирование | ffmpeg |

## Сборка из исходников

Подробно — в [`rust/README-BUILD.md`](rust/README-BUILD.md).

Кратко (Windows, GNU-тулчейн, без администратора):

```powershell
powershell -ExecutionPolicy Bypass -File rust\build.ps1 -Release
```

> Для сборки нужны портативный rustup с тулчейном `x86_64-pc-windows-gnu`
> и MinGW-w64 в пути без пробелов. Скрипт собирает через junction `C:\scd`,
> потому что GNU `ld` ломается на путях с пробелами.

## Структура репозитория

```
rust/                     исходники бэкенда и окна (Rust + Tauri)
  src/                    сервер, загрузки, SoundCloud/YouTube/Spotify, проводник
  build.ps1, env.ps1       сборка release
resources/app/public/     интерфейс (HTML/CSS/JS)
resources/app/vendor/     встроенный Python + yt-dlp  (не в git, см. Releases)
resources/app/bin/        ffmpeg                        (не в git, см. Releases)
data/                     настройки и история           (не в git)
downloads/                скачанная музыка              (не в git)
```

## Что не хранится в git и почему

GitHub не принимает файлы больше 100 МБ, а `ffmpeg` в этой сборке весит ~187 МБ
(один `avcodec-63.dll` — 117 МБ). Поэтому в репозитории только исходники и
интерфейс, а тяжёлые бинарники и готовая сборка — в **Releases**.

Если собираете сами, положите `resources/app/vendor/` (Python + yt-dlp) и
`resources/app/bin/` (ffmpeg) из архива Release рядом с исходниками.

## Приватность

`data/` содержит cookies и токены аккаунтов, `downloads/` — вашу музыку.
Они исключены из git. Не коммитьте их и не передавайте чужой архив с `data/`.
