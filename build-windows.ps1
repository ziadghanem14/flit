# بناء طيّارة ورق على ويندوز
$ErrorActionPreference = "Stop"
cargo build --release
Write-Host ""
Write-Host "تمام، الملف التنفيذي هنا:"
Write-Host "  .\target\release\tayara-waraqa.exe"
Write-Host "شغله وبعدين افتح http://127.0.0.1:47820"
