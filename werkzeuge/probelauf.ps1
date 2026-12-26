# Probelauf auf dem Windows-Rechner von GitHub (nicht für den eigenen PC gedacht: legt ein Benutzerkonto an).
#
# BitCubby verweigert den Start mit Adminrechten, und genau die hat der GitHub-Rechner. Darum läuft
# hier alles unter einem frisch angelegten, normalen Konto mit Zufallskennwort.
#
#   probelauf.ps1 -Exe a.exe,b.exe           jedes Programm starten, muss laufen und sich beenden lassen
#   probelauf.ps1 -Exe bitcubby.exe -Selbsttest   alle Module laden, prüfen, starten, beenden
param([Parameter(Mandatory = $true)][string[]]$Exe, [switch]$Selbsttest)
$ErrorActionPreference = 'Stop'
if (-not $env:GITHUB_ACTIONS) { throw 'Nur für GitHub Actions.' }

$name = 'probe' + (Get-Random -Maximum 99999)
$kw = ConvertTo-SecureString ([guid]::NewGuid().ToString('N') + 'aA1!') -AsPlainText -Force
New-LocalUser -Name $name -Password $kw | Out-Null
Add-LocalGroupMember -SID 'S-1-5-32-545' -Member $name
$konto = New-Object System.Management.Automation.PSCredential("$env:COMPUTERNAME\$name", $kw)

$ordner = "C:\$name"
New-Item -ItemType Directory $ordner | Out-Null
icacls $ordner /grant "${name}:(OI)(CI)M" | Out-Null

function Starten($datei, $argumente) {
    $a = @{ FilePath = $datei; Credential = $konto; LoadUserProfile = $true; WorkingDirectory = $ordner; PassThru = $true }
    if ($argumente) { $a.ArgumentList = $argumente }
    $p = Start-Process @a
    $null = $p.Handle # sonst fehlt später der Exit-Code
    $p
}
function Warten($p, $sekunden) {
    if (-not $p.WaitForExit($sekunden * 1000)) { $p.Kill(); throw "hängt nach $sekunden s" }
    $p.ExitCode
}

# Profil anlegen lassen. Danach zeigen die Umgebungsvariablen auf dieses Konto statt auf das von GitHub:
# Windows leitet daraus ab, wo %APPDATA% liegt.
$null = Warten (Starten "$env:SystemRoot\System32\cmd.exe" @('/c', 'exit')) 60
$profil = (Get-CimInstance Win32_UserProfile | Where-Object SID -eq (Get-LocalUser $name).SID.Value).LocalPath
if (-not $profil) { throw 'Das Prüfkonto hat kein Profil.' }
$env:USERPROFILE = $profil
$env:HOMEPATH = $profil.Substring(2)
$env:APPDATA = "$profil\AppData\Roaming"
$env:LOCALAPPDATA = "$profil\AppData\Local"
$env:TEMP = $env:TMP = "$profil\AppData\Local\Temp"
$env:USERNAME = $name
"Konto $name, Profil $profil"

$fehler = 0
foreach ($e in $Exe) {
    $kurz = Split-Path $e -Leaf
    $ziel = Join-Path $ordner $kurz
    Copy-Item $e $ziel
    try {
        if ($Selbsttest) {
            $code = Warten (Starten $ziel @('--selbsttest', "$ordner\protokoll.txt")) 400
            if (Test-Path "$ordner\protokoll.txt") { Get-Content "$ordner\protokoll.txt" -Encoding UTF8 }
            if ($code -ne 0) { throw "Selbsttest: Code $code" }
        } else {
            $p = Starten $ziel $null
            Start-Sleep 8
            if ($p.HasExited) { throw "endet sofort, Code $($p.ExitCode)" }
            $code = Warten (Starten $ziel @('--beenden')) 40
            if ($code -ne 0) { throw "--beenden: Code $code" }
            $code = Warten $p 10
            if ($code -ne 0) { throw "endet mit Code $code" }
        }
        "ok      $kurz"
    } catch {
        $fehler++
        "FEHLER  ${kurz}: $_"
    }
}
exit $fehler
