# Win Island — AI Agent Hook Guide (Status & Live Checklist)

Win Island menyediakan loopback HTTP hook server lokal di **`http://127.0.0.1:17825`** agar **semua agen AI** (Antigravity, OpenCode, Claude Code, Codex, maupun script otomatisasi) bisa mengirim status kerja dan **checklist / to-do list live** langsung ke tampilan Win Island.

> Catatan: Semua endpoint berjalan lokal (`127.0.0.1`), tanpa API key, dan selalu menggunakan **UTF-8**.

---

## Daftar Endpoint

| Method | Path | Fungsi |
|---|---|---|
| `GET` | `/hook/health` | Cek apakah Win Island sedang aktif |
| `POST` | `/hook/status` | Kirim status (`thinking` / `working` / `waiting` / `done` / `error`) |
| `POST` | `/hook/tasks` | Kirim atau perbarui **live checklist / to-do list** agen AI |
| `GET` | `/hook/tasks` | Baca semua checklist aktif |
| `DELETE` | `/hook/tasks` | Hapus semua checklist |
| `POST` | `/hook/tasks/clear` | Hapus checklist tertentu (`{"agent":"antigravity"}`) atau semua (`{}`) |
| `POST` | `/hook/decision` | Minta izin/pilihan user secara interaktif di Win Island |

---

## Format `POST /hook/tasks`

```json
{
  "agent": "antigravity",
  "title": "Upgrade Win Island",
  "cwd": "C:\\Users\\Admin\\.gemini\\antigravity\\scratch\\winlet-custom",
  "items": [
    { "text": "Tambah endpoint /hook/tasks", "status": "done" },
    { "text": "Build via GitHub Actions", "status": "in_progress" },
    { "text": "Install win-island.exe", "status": "pending" }
  ]
}
```

Status item yang didukung: `pending`, `in_progress`, `done`, `failed`, `skipped`.
- Path `cwd` di UI Win Island bisa langsung **diklik untuk membuka foldernya di Explorer**.
- Jika `items` dikosongkan (`[]`), checklist agen tersebut dihapus otomatis.
- Checklist akan muncul di **widget To-Do List** (termasuk tab `to do list`) sekaligus di tab **Agents**.

---

## Contoh Pemanggilan

### PowerShell 5.1 (UTF-8 aman)
```powershell
$body = @{
  agent = "antigravity"
  title = "Refactor Project"
  cwd   = (Get-Location).Path
  items = @(
    @{ text = "Audit files"; status = "done" },
    @{ text = "Edit backend"; status = "in_progress" },
    @{ text = "Run tests"; status = "pending" }
  )
} | ConvertTo-Json -Depth 4

$bytes = [System.Text.Encoding]::UTF8.GetBytes($body)
try {
  Invoke-RestMethod -Method Post -Uri "http://127.0.0.1:17825/hook/tasks" `
    -ContentType "application/json; charset=utf-8" -Body $bytes -TimeoutSec 2 | Out-Null
} catch {}
```

### Python
```python
import json, urllib.request

payload = {
    "agent": "opencode",
    "title": "Fix bug",
    "cwd": "C:/project",
    "items": [
        {"text": "Read logs", "status": "done"},
        {"text": "Patch code", "status": "in_progress"},
    ],
}
req = urllib.request.Request(
    "http://127.0.0.1:17825/hook/tasks",
    data=json.dumps(payload).encode("utf-8"),
    headers={"Content-Type": "application/json; charset=utf-8"},
    method="POST",
)
try:
    urllib.request.urlopen(req, timeout=2).read()
except Exception:
    pass
```

### curl
```bash
curl -s -X POST http://127.0.0.1:17825/hook/status \
  -H "Content-Type: application/json" \
  -d '{"agent":"claude","state":"working","detail":"Running build"}'
```
