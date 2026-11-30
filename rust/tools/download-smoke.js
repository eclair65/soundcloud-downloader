'use strict';
// Проверка полного цикла: поиск → постановка в очередь → yt-dlp → mp3 на диске.
const fs = require('fs');
const path = require('path');

const base = process.argv[2] || 'http://127.0.0.1:12161';
const targetDir = process.argv[3];

async function api(p, options = {}) {
  const res = await fetch(base + p, {
    method: options.method || 'GET',
    headers: options.body ? { 'content-type': 'application/json' } : undefined,
    body: options.body ? JSON.stringify(options.body) : undefined,
  });
  const text = await res.text();
  try {
    return { status: res.status, data: JSON.parse(text) };
  } catch {
    return { status: res.status, data: text };
  }
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

(async () => {
  const original = (await api('/api/settings')).data.settings;
  if (targetDir) {
    const put = await api('/api/settings', { method: 'PUT', body: { downloadDir: targetDir } });
    console.log('папка загрузок:', put.data.settings.downloadDir);
  }

  const search = await api('/api/search?q=' + encodeURIComponent('rick astley never gonna give you up'));
  const track = (search.data.entries || []).find((e) => e.type === 'track');
  if (!track) {
    console.log('FAIL: не нашёл трек для проверки');
    process.exit(1);
  }
  console.log('трек:', track.artist, '—', track.title, `(${track.url})`);

  const enqueue = await api('/api/downloads', {
    method: 'POST',
    body: { items: [track], quality: '320', embedCover: true },
  });
  if (enqueue.status !== 200) {
    console.log('FAIL: не поставилось в очередь:', enqueue.status, JSON.stringify(enqueue.data));
    process.exit(1);
  }
  console.log('в очереди:', enqueue.data.jobIds.length, 'папка:', enqueue.data.dir);

  const deadline = Date.now() + 300000;
  let job = null;
  while (Date.now() < deadline) {
    await sleep(1500);
    const state = await api('/api/downloads');
    job = (state.data.jobs || []).find((j) => enqueue.data.jobIds.includes(j.id));
    if (job) {
      process.stdout.write(`\r  ${job.status} ${job.progress}% ${job.speed || ''} ${job.error || ''}            `);
    }
    if (job && ['done', 'error', 'canceled', 'skipped'].includes(job.status)) break;
  }
  console.log('');

  const ok = job && ['done', 'skipped'].includes(job.status) && job.file && fs.existsSync(job.file);
  if (ok) {
    const size = fs.statSync(job.file).size;
    console.log(`OK: ${job.file} (${Math.round(size / 1024)} КБ)`);
  } else {
    console.log('FAIL:', job ? `${job.status} — ${job.error}` : 'задача не найдена');
  }

  if (targetDir) {
    await api('/api/settings', { method: 'PUT', body: { downloadDir: original.downloadDir } });
    console.log('папка загрузок возвращена:', original.downloadDir);
  }

  if (ok) {
    const tags = path.dirname(job.file);
    console.log('в папке:', fs.readdirSync(tags).join(', '));
  }
  process.exit(ok ? 0 : 1);
})();
