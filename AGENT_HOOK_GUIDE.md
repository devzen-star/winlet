# Win Island — AI Agent Hook Guide (v3)

Win Island menyediakan loopback HTTP hook server lokal di **`http://127.0.0.1:17825`** agar **semua agen AI** (Antigravity, OpenCode, Claude Code, Codex, maupun skrip otomatisasi) dapat mengirim status kerja, live checklist, mengisi To-Do List pribadi via protokol `win-island-todo/v1`, memeriksa layout yang aman, memasang widget baru, dan menambah shortcut aplikasi **secara live tanpa menyentuh kode utama**.

> Semua endpoint hanya mendengarkan koneksi lokal **`127.0.0.1`**, tanpa API key, dan selalu memakai encoding **UTF-8**.

---

## Aturan Wajib AI (BOLEH vs DILARANG)

### BOLEH (Aman & Direkomendasikan)
- Memeriksa **`GET /hook/layout`** terlebih dahulu sebelum menambah widget atau memilih target tab.
- Mengirim status kerja dan checklist progress ke tab robot (**`Agents`**) lewat **`POST /hook/status`** dan **`POST /hook/tasks`** (AI Tasks terpisah dari To-Do List pribadi pengguna).
- **Wajib mencantumkan asal percakapan/sesi:** awali `title` di `/hook/tasks` dan `detail` di `/hook/status` dengan `[Chat: <nama/topik conversation>]` (contoh: `"[Chat: Horizon AI] Upgrade Win Island"`), serta isi `cwd` bila ada, supaya saat satu agen menjalankan banyak tugas, pengguna langsung tahu checklist itu berasal dari conversation mana.
- Membaca **`GET /hook/todo`** dan menambah item To-Do pribadi lewat **`POST /hook/todo`** dengan **`mode: "append"`** (default).
- Menambahkan widget baru lewat **`POST /hook/widgets`** hanya pada slot kosong yang tersedia (`can_fit_1x1`, `can_fit_1x2`, `can_fit_2x1`) atau dengan membuat tab kustom baru (`create_tab_label`).
- Melihat shortcut lewat **`GET /hook/shortcuts`** dan menambahkan shortcut aplikasi lewat **`POST /hook/shortcuts`** (via `query` pencarian Windows atau `path` langsung).

### DILARANG (Ketat)
- **DILARANG** menghapus, menimpa, atau mengacak urutan tab maupun widget pribadi yang sudah ditata pengguna. Server hook sengaja bersifat **safe-additive** (tidak menyediakan endpoint hapus/overwrite layout).
- **DILARANG** memakai `mode: "replace"` pada **`POST /hook/todo`** tanpa izin eksplisit dari pengguna.
- **DILARANG** mengedit file `data/config.json` secara langsung lewat filesystem — selalu gunakan HTTP hook agar struktur grid 2×4 tervalidasi dan UI ikut ter-refresh secara live.
- **DILARANG** menampilkan atau mengganggu alur kerja apabila Win Island sedang offline (tangani error HTTP secara diam-diam dengan timeout pendek `2s`).

---

## Daftar Lengkap Endpoint (`http://127.0.0.1:17825`)

| Method | Path | Fungsi |
|---|---|---|
| `GET` | `/hook/health` | Cek apakah Win Island aktif + daftar endpoint |
| `POST` | `/hook/status` | Kirim status (`thinking` / `working` / `waiting` / `done` / `error`) |
| `POST` | `/hook/tasks` | Kirim/perbarui live checklist AI (**tampil hanya di tab `Agents`**) |
| `GET` | `/hook/tasks` | Baca semua checklist AI aktif |
| `DELETE` | `/hook/tasks` | Hapus semua checklist AI |
| `POST` | `/hook/tasks/clear` | Hapus checklist AI tertentu (`{"agent":"antigravity"}`) atau semua (`{}`) |
| `POST` | `/hook/decision` | Minta izin/pilihan pengguna secara interaktif |
| `GET` | `/hook/layout` | Peta tab, kapasitas grid 2×4, slot kosong aman, & daftar `supported_kinds` |
| `GET` | `/hook/todo` | Baca semua widget `todo_list` beserta itemnya (`win-island-todo/v1`) |
| `POST` | `/hook/todo` | Tambah item ke To-Do List (`mode: "append"` default, `"replace"` opsional) |
| `POST` | `/hook/widgets` | Tambah widget baru secara aman ke slot kosong / custom tab baru (`409` jika penuh) |
| `GET` | `/hook/shortcuts` | Daftar shortcut di dock bawah (tanpa data ikon base64) |
| `POST` | `/hook/shortcuts` | Tambah shortcut baru via `query` pencarian Windows atau `path` |

---

## 1. Live Checklist AI (`POST /hook/tasks`)

Tampil **hanya di tab robot (`Agents`)** agar tidak bercampur dengan To-Do List pribadi pengguna.

```json
{
  "agent": "antigravity",
  "title": "[Chat: Horizon AI] Upgrade Win Island",
  "cwd": "C:\\Users\\Admin\\.gemini\\antigravity\\scratch\\winlet-custom",
  "items": [
    { "text": "Audit layout & hooks", "status": "done" },
    { "text": "Build via GitHub Actions", "status": "in_progress" },
    { "text": "Install & verify", "status": "pending" }
  ]
}
```

- Status item yang didukung: `pending`, `in_progress`, `done`, `failed`, `skipped`.
- Jika satu agen (mis. `antigravity`) menjalankan beberapa conversation sekaligus, prefix `[Chat: <nama conversation>]` wajib disertakan di `title` (dan `detail` pada `/hook/status`) agar asal checklist selalu jelas. (Jika ingin menampilkan lebih dari satu kartu terpisah di tab `Agents`, gunakan ID agen yang mencerminkan sesi, misalnya `"antigravity-horizon"` atau tetap `"antigravity"` dengan prefix `[Chat: ...]`).

---

## 2. Protokol To-Do List (`win-island-todo/v1`)

Dapat digunakan lewat **`POST /hook/todo`** maupun ditempel manual lewat tombol **`JSON`** di dalam widget To-Do List.

```json
{
  "protocol": "win-island-todo/v1",
  "mode": "append",
  "target_tab": "to do list",
  "items": [
    { "text": "Belanja kebutuhan mingguan", "done": false },
    { "text": "Balas pesan klien", "done": false }
  ]
}
```

- `mode`: `"append"` (default, aman) atau `"replace"` (**hanya jika pengguna meminta secara eksplisit**).
- `target_tab`: opsional (ID tab atau nama tab *case-insensitive*). Bisa juga memakai `widget_id` spesifik dari `GET /hook/todo`.
- `title`: opsional untuk mengubah judul widget bila diisi.
- Jika belum ada widget `todo_list` sama sekali, server mengembalikan `404` — tambahkan dulu lewat `POST /hook/widgets`.

---

## 3. Cek Peta Layout Aman (`GET /hook/layout`)

Sebelum menambah widget, **wajib** panggil `GET /hook/layout`. Contoh respons ringkas:

```json
{
  "ok": true,
  "grid": { "cols": 2, "rows": 4, "total_cells": 8 },
  "rules": {
    "safe_additive_only": true,
    "must_check_layout_first": true,
    "do_not_edit_config_json_directly": true
  },
  "supported_kinds": [
    { "kind": "todo_list", "default_span": "half", "default_rows": 2 },
    { "kind": "quick_timers", "default_span": "half", "default_rows": 1 }
  ],
  "tabs": [
    {
      "id": "home",
      "label": "Home",
      "is_custom": false,
      "used_cells": 8,
      "free_cells": 0,
      "has_space": false,
      "can_fit_1x1": false,
      "can_fit_1x2": false,
      "can_fit_2x1": false,
      "widgets": [...]
    }
  ]
}
```

---

## 4. Tambah Widget Secara Aman (`POST /hook/widgets`)

```json
{
  "create_tab_label": "Fokus",
  "create_tab_icon": "sparkles",
  "kind": "quick_timers",
  "title": "Timer Fokus",
  "span": "half",
  "rows": 1
}
```

- Gunakan `tab_id` (misalnya `"home"` atau ID/nama custom tab) **hanya jika `has_space` dan ukuran yang sesuai (`can_fit_*`) bernilai `true`**.
- Jika tab penuh, server mengembalikan **`409 Conflict`** tanpa menghapus atau menggeser widget lama. Gunakan `create_tab_label` untuk membuat tab kustom baru dengan aman.

---

## 5. Tambah Shortcut Aplikasi (`POST /hook/shortcuts`)

Menggunakan mesin pencarian aplikasi Windows bawaan Win Island (`query`) atau path langsung (`path`):

```json
{ "query": "Visual Studio Code" }
```
atau:
```json
{ "name": "Notepad", "path": "C:\\Windows\\System32\\notepad.exe" }
```

Jika path sudah ada di dock bawah, server mengembalikan `200 OK` dengan `"added": false` (tidak menggandakan shortcut).

---

## Contoh Pemanggilan

### PowerShell 5.1 (UTF-8 aman)
```powershell
# Contoh 1: Update status & checklist (wajib prefix [Chat: <topik>])
$taskBody = @{
  agent = "antigravity"
  title = "[Chat: Horizon AI] Upgrade Win Island"
  cwd   = (Get-Location).Path
  items = @(
    @{ text = "Edit kode"; status = "done" },
    @{ text = "Build & verifikasi"; status = "in_progress" }
  )
} | ConvertTo-Json -Depth 4
$taskBytes = [System.Text.Encoding]::UTF8.GetBytes($taskBody)
try {
  Invoke-RestMethod -Method Post -Uri "http://127.0.0.1:17825/hook/tasks" `
    -ContentType "application/json; charset=utf-8" -Body $taskBytes -TimeoutSec 2 | Out-Null
} catch {}

# Contoh 2: Tambah item To-Do pribadi (selalu default append)
$body = @{
  protocol   = "win-island-todo/v1"
  mode       = "append"
  target_tab = "to do list"
  items      = @(
    @{ text = "Contoh tugas baru"; done = $false }
  )
} | ConvertTo-Json -Depth 4

$bytes = [System.Text.Encoding]::UTF8.GetBytes($body)
try {
  Invoke-RestMethod -Method Post -Uri "http://127.0.0.1:17825/hook/todo" `
    -ContentType "application/json; charset=utf-8" -Body $bytes -TimeoutSec 2 | Out-Null
} catch {}
```

### Python
```python
import json, urllib.request

req = urllib.request.Request("http://127.0.0.1:17825/hook/layout", method="GET")
with urllib.request.urlopen(req, timeout=2) as res:
    print(json.loads(res.read().decode("utf-8")))
```

### curl
```bash
curl -s http://127.0.0.1:17825/hook/layout
curl -s -X POST http://127.0.0.1:17825/hook/shortcuts \
  -H "Content-Type: application/json" \
  -d '{"query":"Notepad"}'
```
