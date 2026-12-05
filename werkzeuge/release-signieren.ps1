# BitCubby – Release von Hand signieren (NUR Notfall, normalerweise macht das der GitHub-Ablauf)
#
# Gebraucht nur, falls der Automatik-Schlüssel bei GitHub verloren geht oder ersetzt werden muss:
# Updates mit dem Schlüssel auf dem PC des Herausgebers nimmt jede BitCubby-Version an.
#
# Prüft, dass die EXE genau die angegebene Version hat, und schreibt daneben die signierte
# update.txt (Version, Größe, SHA-256). Danach öffnet es die GitHub-Seite für das neue Release
# und den Ordner mit den beiden Dateien zum Hochziehen.
#
# Aufruf:
#   & .\werkzeuge\release-signieren.ps1 -Exe .\bitcubby.exe -Version 1.2.3
#
# Optional: -Notes "…" (Kurz-Hinweis), -NoBrowser öffnet nichts.

param(
    [Parameter(Mandatory = $true)][string]$Exe,
    [string]$Version = '',
    [string]$Notes = '',
    [string]$Release = '',
    [string]$Repo = 'joop0810/BitCubby',
    [switch]$NoBrowser
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Core
$name = 'Bitwedel BitCubby Update'

# --- RELEASE.md lesen: Kopf (version/title/notes) bis "---", danach der Text für GitHub
if (-not $Release) { $Release = Join-Path (Split-Path $PSScriptRoot) 'RELEASE.md' }
$title = ''
$body = ''
if (Test-Path $Release) {
    $raw = (Get-Content -LiteralPath $Release -Encoding UTF8 -Raw) -replace "`r", ''
    $parts = $raw -split "`n---`n", 2
    foreach ($line in ($parts[0] -split "`n")) {
        if ($line -match '^\s*(version|title|notes)\s*:\s*(.*)$') {
            switch ($Matches[1]) {
                'version' { if (-not $Version) { $Version = $Matches[2].Trim() } }
                'title' { $title = $Matches[2].Trim() }
                'notes' { if (-not $Notes) { $Notes = $Matches[2].Trim() } }
            }
        }
    }
    if ($parts.Count -gt 1) { $body = $parts[1].Trim() }
} elseif (-not $Version) {
    throw "RELEASE.md nicht gefunden ($Release) – oder -Version angeben."
}
if (-not $title) { $title = "BitCubby $Version" }

if ($Version -notmatch '^\d{1,4}\.\d{1,4}\.\d{1,4}$') { throw 'Version bitte im Format 1.2.3 angeben.' }
$path = (Resolve-Path $Exe).Path
$bytes = [System.IO.File]::ReadAllBytes($path)
if ($bytes.Length -lt 1024 -or $bytes[0] -ne 0x4D -or $bytes[1] -ne 0x5A) { throw 'Das ist keine EXE-Datei.' }

# Steht die Version auch wirklich in der EXE?
$fileVersion = (Get-Item $path).VersionInfo.FileVersion
if ($fileVersion -ne $Version) { throw "Die EXE hat Version '$fileVersion', angegeben ist '$Version'." }

$sha = [System.Security.Cryptography.SHA256]::Create()
$hash = ($sha.ComputeHash($bytes) | ForEach-Object { $_.ToString('x2') }) -join ''
$notesLine = ($Notes -replace "`r", '') -replace "`n", '\n'

$text = "bitcubby-update 1`nversion=$Version`nsize=$($bytes.Length)`nsha256=$hash`nnotes=$notesLine`n"
$msg = [System.Text.Encoding]::UTF8.GetBytes($text)

if (-not [System.Security.Cryptography.CngKey]::Exists($name)) { throw 'Kein Update-Schlüssel gefunden – erst update-schluessel-erstellen.ps1 ausführen.' }
$key = [System.Security.Cryptography.CngKey]::Open($name)
$ec = New-Object System.Security.Cryptography.ECDsaCng($key)
$ec.HashAlgorithm = [System.Security.Cryptography.CngAlgorithm]::Sha256
$sig = $ec.SignData($msg)                       # 64 Byte: r ‖ s
if (-not $ec.VerifyData($msg, $sig)) { throw 'Signatur-Selbsttest fehlgeschlagen.' }
$sigHex = ($sig | ForEach-Object { $_.ToString('x2') }) -join ''

$out = Join-Path (Split-Path $path) 'update.txt'
[System.IO.File]::WriteAllBytes($out, [System.Text.Encoding]::UTF8.GetBytes($text + "sig=$sigHex`n"))

Write-Host "update.txt geschrieben: $out" -ForegroundColor Green
Write-Host "Version $Version · $($bytes.Length) Byte · SHA-256 $hash"
Write-Host "Titel: $title"
Write-Host ''

if ($Repo -notmatch '^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$') { throw 'Repo bitte als Besitzer/Name angeben.' }
$url = "https://github.com/$Repo/releases/new?tag=v$Version" +
    "&title=" + [uri]::EscapeDataString($title) +
    "&body=" + [uri]::EscapeDataString($body)
if ($NoBrowser) {
    Write-Host "Release-Seite: $url"
} else {
    Write-Host 'Öffne die Release-Seite (Tag, Titel und Text sind ausgefüllt) und den Ordner mit den Dateien.' -ForegroundColor Cyan
    Write-Host 'Dort bitcubby.exe und update.txt in das Feld „Attach binaries“ ziehen, Label „None“ lassen, „Publish release“.'
    Start-Process $url
    Start-Process explorer.exe "/select,`"$out`""
}
