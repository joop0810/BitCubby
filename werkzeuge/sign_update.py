#!/usr/bin/env python3
"""update.txt für eine BitCubby-EXE erzeugen und signieren (für den GitHub-Ablauf).

Aufruf: sign_update.py <bitcubby.exe> <version> <notes> <schlüssel.pem> <erwarteter-öffentlicher-schlüssel-hex> <ausgabe> [<modul> …]

<modul> ist entweder „id=pfad.exe“ (eigenes Modul, gleiche Version wie BitCubby) oder
„id:version:größe:sha256“ (Modul aus einem anderen Repository, z. B. BitSmooth).

Format genau wie release-signieren.ps1:
  bitcubby-update 1\nversion=…\nsize=…\nsha256=…\nnotes=…\nmodul=<id> <version> <größe> <sha256>\n…\nsig=<r‖s hex>\n
Signatur: ECDSA P-256 über SHA-256 der Zeilen vor „sig=“, über OpenSSL.
"""
import hashlib, os, re, subprocess, sys, tempfile

def der_to_rs(der: bytes) -> bytes:
    # SEQUENCE { INTEGER r, INTEGER s }
    def read_len(b, i):
        n = b[i]; i += 1
        if n & 0x80:
            k = n & 0x7F; n = int.from_bytes(b[i:i + k], 'big'); i += k
        return n, i
    if der[0] != 0x30: raise ValueError('keine DER-Signatur')
    _, i = read_len(der, 1)
    out = b''
    for _ in range(2):
        if der[i] != 0x02: raise ValueError('kein INTEGER')
        n, i = read_len(der, i + 1)
        v = der[i:i + n].lstrip(b'\0'); i += n
        if len(v) > 32: raise ValueError('Zahl zu groß')
        out += v.rjust(32, b'\0')
    return out

def load_key(keyfile: str, d: str) -> str:
    """Secret einlesen und als DER ablegen. Robust gegen Einfüge-Fehler (\\r, Leerzeichen, Zeilenlängen).
    Meldet bei Problemen nur Form und Länge, nie Inhalt."""
    raw = open(keyfile, 'rb').read()
    text = raw.decode('ascii', 'replace').replace('\r', '')
    begin = re.search(r'-----BEGIN ([A-Z ]+)-----', text)
    end = re.search(r'-----END ([A-Z ]+)-----', text)
    if not begin or not end or end.start() < begin.end():
        hexish = re.fullmatch(r'\s*[0-9a-fA-F]+\s*', text) is not None
        sys.exit(f'Secret ist kein PEM-Schlüssel (Länge {len(raw)} Byte, BEGIN gefunden: {bool(begin)}, '
                 f'END gefunden: {bool(end)}, nur Hex-Zeichen: {hexish})')
    body = re.sub(r'\s+', '', text[begin.end():end.start()])
    if not re.fullmatch(r'[A-Za-z0-9+/]+={0,2}', body):
        sys.exit(f'Secret „{begin.group(1)}“ enthält ungültige Zeichen (Länge {len(body)})')
    import base64
    der = base64.b64decode(body)
    if begin.group(1) != 'PRIVATE KEY':
        sys.exit(f'Secret ist „{begin.group(1)}“, erwartet „PRIVATE KEY“ (DER {len(der)} Byte)')
    k = os.path.join(d, 'key.der')
    fd = os.open(k, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, 'wb') as f: f.write(der)
    r = subprocess.run(['openssl', 'pkey', '-inform', 'DER', '-in', k, '-noout'], capture_output=True, text=True)
    if r.returncode:
        err = ' | '.join(l for l in r.stderr.splitlines() if l.strip())[:600]
        sys.exit(f'OpenSSL kann den Schlüssel nicht lesen (DER {len(der)} Byte): {err}')
    return k

def exe_lesen(pfad: str, version: str) -> bytes:
    data = open(pfad, 'rb').read()
    if len(data) < 1024 or data[:2] != b'MZ': sys.exit(f'{pfad}: keine EXE')
    if len(data) > 20 * 1024 * 1024: sys.exit(f'{pfad}: zu groß')
    # Version muss in der EXE stehen (Versionsinfo, UTF-16)
    if version.encode('utf-16-le') not in data: sys.exit(f'{pfad} trägt nicht die Version {version}')
    return data

def modul_zeile(m: str, version: str) -> str:
    fremd = re.fullmatch(r'([a-z]{1,20}):(\d{1,4}\.\d{1,4}\.\d{1,4}):(\d{4,8}):([0-9a-f]{64})', m)
    if fremd: return 'modul=' + ' '.join(fremd.groups()) + '\n'
    eigen = re.fullmatch(r'([a-z]{1,20})=(.+)', m)
    if not eigen: sys.exit(f'Modul-Angabe ungültig: {m}')
    data = exe_lesen(eigen.group(2), version)
    return f'modul={eigen.group(1)} {version} {len(data)} {hashlib.sha256(data).hexdigest()}\n'

def main():
    exe, version, notes, keyfile, want_pub, out = sys.argv[1:7]
    if not re.fullmatch(r'\d{1,4}\.\d{1,4}\.\d{1,4}', version): sys.exit('Version ungültig')
    data = exe_lesen(exe, version)
    notes = notes.replace('\r', '').replace('\n', '\\n')
    text = f'bitcubby-update 1\nversion={version}\nsize={len(data)}\nsha256={hashlib.sha256(data).hexdigest()}\nnotes={notes}\n'
    text += ''.join(modul_zeile(m, version) for m in sys.argv[7:])
    if len(text) > 15000: sys.exit('update.txt wird zu groß')
    with tempfile.TemporaryDirectory() as d:
        keyfile = load_key(keyfile, d)
        # Schlüssel muss zum eingebauten öffentlichen Schlüssel passen
        pub = subprocess.run(['openssl', 'pkey', '-inform', 'DER', '-in', keyfile, '-pubout', '-outform', 'DER'], check=True, capture_output=True).stdout
        if pub[-64:].hex() != want_pub.lower(): sys.exit('Secret passt nicht zum öffentlichen Schlüssel in update.rs')
        m = os.path.join(d, 'msg'); s = os.path.join(d, 'sig')
        open(m, 'wb').write(text.encode())
        subprocess.run(['openssl', 'dgst', '-sha256', '-sign', keyfile, '-keyform', 'DER', '-out', s, m], check=True)
        sig = der_to_rs(open(s, 'rb').read())
        # Selbsttest mit dem öffentlichen Schlüssel
        p = os.path.join(d, 'pub.der'); open(p, 'wb').write(pub)
        subprocess.run(['openssl', 'dgst', '-sha256', '-verify', p, '-keyform', 'DER', '-signature', s, m], check=True, capture_output=True)
    open(out, 'wb').write((text + f'sig={sig.hex()}\n').encode())
    print(f'update.txt: Version {version}, {len(data)} Byte, {len(sys.argv) - 7} Module')

if __name__ == '__main__':
    main()
