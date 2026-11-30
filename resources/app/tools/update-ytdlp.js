'use strict';

/**
 * Обновление встроенного yt-dlp до последней версии.
 * Запуск: node tools/update-ytdlp.js (или «Обновить yt-dlp.bat»).
 */

const fs = require('fs');
const path = require('path');
const { spawnSync } = require('child_process');

const ROOT = path.resolve(__dirname, '..');
const PYTHON = path.join(ROOT, 'vendor', 'python', 'python.exe');
const TMP = path.join(ROOT, 'tmp');
const ARCHIVE = path.join(TMP, 'yt-dlp-update.tar.gz');
const EXTRACT = path.join(TMP, 'yt-dlp-update');
const DEST = path.join(ROOT, 'vendor', 'python', 'yt_dlp');

async function main() {
  console.log('Скачиваем последнюю версию yt-dlp с GitHub...');
  const res = await fetch('https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.tar.gz', {
    redirect: 'follow',
  });
  if (!res.ok) throw new Error('Не удалось скачать архив: HTTP ' + res.status);
  const buf = Buffer.from(await res.arrayBuffer());
  fs.mkdirSync(TMP, { recursive: true });
  fs.writeFileSync(ARCHIVE, buf);
  console.log(`Загружено ${(buf.length / 1024 / 1024).toFixed(1)} МБ`);

  fs.rmSync(EXTRACT, { recursive: true, force: true });
  fs.mkdirSync(EXTRACT, { recursive: true });
  const tar = spawnSync('tar', ['-xzf', ARCHIVE, '-C', EXTRACT], { stdio: 'inherit' });
  if (tar.status !== 0) throw new Error('Не удалось распаковать архив (tar).');

  const source = path.join(EXTRACT, 'yt-dlp', 'yt_dlp');
  if (!fs.existsSync(source)) throw new Error('В архиве не найден каталог yt_dlp.');
  fs.rmSync(DEST, { recursive: true, force: true });
  fs.cpSync(source, DEST, { recursive: true });

  fs.rmSync(EXTRACT, { recursive: true, force: true });
  fs.rmSync(ARCHIVE, { force: true });

  const check = spawnSync(PYTHON, ['-m', 'yt_dlp', '--version'], { stdio: 'inherit' });
  if (check.status !== 0) throw new Error('Обновлённый yt-dlp не запускается.');
  console.log('Готово: yt-dlp обновлён.');
}

main().catch((err) => {
  console.error('Ошибка обновления:', err.message);
  process.exit(1);
});
