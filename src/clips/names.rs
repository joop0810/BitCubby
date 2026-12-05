//! Lesbarer Spielname für Ordner und Dateinamen: „Fortnite“ statt
//! „FortniteClient-Win64-Shipping.exe“. Reihenfolge:
//! 1. eingebaute Liste bekannter Spiele mit kryptischem EXE-Namen
//! 2. Sonderfall Java (Minecraft Java Edition läuft als `javaw.exe`): Fenstertitel
//! 3. Produktname aus den Versionsinfos der EXE (nur gelesen; `version.dll` nur aus System32)
//! 4. bereinigter EXE-Name (ohne „-Win64-Shipping“, „_x64“ usw.)
//!
//! Das Ergebnis ist immer ein unbedenklicher Datei-/Ordnername (max. 40 Zeichen).

const MAX: usize = 40;

/// EXE-Name (klein) → Spielname
const KNOWN: &[(&str, &str)] = &[
    ("fortniteclient-win64-shipping.exe", "Fortnite"),
    ("fortniteclient-win64-shipping_eac_eos.exe", "Fortnite"),
    ("fortniteclient-win64-shipping_be.exe", "Fortnite"),
    ("r5apex.exe", "Apex Legends"),
    ("r5apex_dx12.exe", "Apex Legends"),
    ("cs2.exe", "Counter-Strike 2"),
    ("csgo.exe", "Counter-Strike"),
    ("valorant-win64-shipping.exe", "VALORANT"),
    ("minecraft.windows.exe", "Minecraft"),
    ("minecraftlauncher.exe", "Minecraft"),
    ("league of legends.exe", "League of Legends"),
    ("dota2.exe", "Dota 2"),
    ("overwatch.exe", "Overwatch"),
    ("rocketleague.exe", "Rocket League"),
    ("gta5.exe", "GTA V"),
    ("gta5_enhanced.exe", "GTA V"),
    ("playgtav.exe", "GTA V"),
    ("rdr2.exe", "Red Dead Redemption 2"),
    ("tslgame.exe", "PUBG"),
    ("escapefromtarkov.exe", "Escape from Tarkov"),
    ("rainbowsix.exe", "Rainbow Six Siege"),
    ("rainbowsix_vulkan.exe", "Rainbow Six Siege"),
    ("rainbowsix_be.exe", "Rainbow Six Siege"),
    ("destiny2.exe", "Destiny 2"),
    ("eldenring.exe", "Elden Ring"),
    ("cyberpunk2077.exe", "Cyberpunk 2077"),
    ("witcher3.exe", "The Witcher 3"),
    ("bg3.exe", "Baldur's Gate 3"),
    ("bg3_dx11.exe", "Baldur's Gate 3"),
    ("helldivers2.exe", "Helldivers 2"),
    ("bf2042.exe", "Battlefield 2042"),
    ("marvel-win64-shipping.exe", "Marvel Rivals"),
    ("palworld-win64-shipping.exe", "Palworld"),
    ("eurotrucks2.exe", "Euro Truck Simulator 2"),
    ("amtrucks.exe", "American Truck Simulator"),
    ("forzahorizon5.exe", "Forza Horizon 5"),
    ("forzahorizon4.exe", "Forza Horizon 4"),
    ("starfield.exe", "Starfield"),
    ("rustclient.exe", "Rust"),
    ("deadbydaylight-win64-shipping.exe", "Dead by Daylight"),
    ("pathofexile.exe", "Path of Exile"),
    ("pathofexile_x64.exe", "Path of Exile"),
    ("pathofexilesteam.exe", "Path of Exile"),
    ("pathofexile_x64steam.exe", "Path of Exile"),
    ("wow.exe", "World of Warcraft"),
    ("diablo iv.exe", "Diablo IV"),
    ("sotgame.exe", "Sea of Thieves"),
    ("fifa23.exe", "FIFA 23"),
    ("fc24.exe", "EA SPORTS FC 24"),
    ("fc25.exe", "EA SPORTS FC 25"),
    ("rocketleague-win64-shipping.exe", "Rocket League"),
    ("thefinals.exe", "THE FINALS"),
];

/// Produktnamen, die nur die Engine oder einen Starter nennen
const GENERIC: &[&str] = &[
    "unreal engine",
    "ue4",
    "ue5",
    "unity",
    "unityplayer",
    "bootstrappackagedgame",
    "java(tm) platform se binary",
    "openjdk platform binary",
    "java",
    "launcher",
    "game",
    "application",
    "godot engine",
];

/// Typische Anhängsel von EXE-Namen
const SUFFIXES: &[&str] = &[
    "-win64-shipping",
    "-wingdk-shipping",
    "-win64-test",
    "-win64",
    "_win64",
    "-shipping",
    "_x64",
    "_x86",
    "x64",
    "_dx12",
    "_dx11",
    "_vulkan",
    "_be",
    "_eac",
    "client",
];

/// Lesbarer Name aus EXE-Pfad und Fenstertitel. `product` liefert den Produktnamen der EXE.
pub fn game_name(exe_path: &str, title: &str, product: impl FnOnce(&str) -> Option<String>) -> String {
    let file = exe_path.rsplit(['\\', '/']).next().unwrap_or(exe_path);
    let lower = file.to_lowercase();
    if let Some((_, n)) = KNOWN.iter().find(|(e, _)| *e == lower) {
        return (*n).to_string();
    }
    if matches!(lower.as_str(), "javaw.exe" | "java.exe") {
        let t = title.trim_start();
        if t.starts_with("Minecraft") {
            return "Minecraft".into();
        }
        // anderes Java-Spiel: erstes Wort des Titels
        let first = clean(t.split([' ', '-', ':']).next().unwrap_or(""));
        return if first.is_empty() { "Java-Spiel".into() } else { first };
    }
    // Versionsinfos nur aus einem vollständigen Pfad lesen (nie über die Suchreihenfolge)
    if let Some(p) = exe_path.contains('\\').then(|| product(exe_path)).flatten() {
        let p = clean(&p);
        if !p.is_empty() && !GENERIC.contains(&p.to_lowercase().as_str()) && p.chars().any(|c| c.is_alphabetic()) {
            return p;
        }
    }
    let mut stem = file.to_string();
    if stem.to_lowercase().ends_with(".exe") {
        stem.truncate(stem.len() - 4);
    }
    // Anhängsel mehrfach abschneiden („Foo-Win64-Shipping_BE“)
    loop {
        let l = stem.to_lowercase();
        match SUFFIXES.iter().find(|s| l.ends_with(*s) && l.len() > s.len()) {
            Some(s) => stem.truncate(stem.len() - s.len()),
            None => break,
        }
    }
    let n = clean(&stem);
    if n.is_empty() {
        "Clip".into()
    } else {
        n
    }
}

/// Unbedenklicher Datei-/Ordnername: erlaubte Zeichen, ohne Punkte/Leerzeichen am Ende,
/// keine reservierten Gerätenamen (CON, NUL, COM1 …), max. 40 Zeichen.
pub fn clean(s: &str) -> String {
    let t: String = s
        .chars()
        .map(|c| if c == '™' || c == '®' { ' ' } else { c })
        .filter(|c| c.is_alphanumeric() || " -_'&()+!,.".contains(*c))
        .collect();
    let t: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut t: String = t.chars().take(MAX).collect();
    while t.ends_with(['.', ' ']) {
        t.pop();
    }
    while t.starts_with(['.', ' ']) {
        t.remove(0);
    }
    let up = t.to_uppercase();
    let base = up.split('.').next().unwrap_or("");
    let reserved = matches!(base, "CON" | "PRN" | "AUX" | "NUL")
        || ((base.starts_with("COM") || base.starts_with("LPT")) && base.len() == 4 && base.as_bytes()[3].is_ascii_digit());
    if reserved {
        t.push('_');
    }
    t
}

/// Produktname aus den Versionsinfos einer EXE (nur lesen)
#[cfg(windows)]
pub fn product_name(exe: &str) -> Option<String> {
    type Size = unsafe extern "system" fn(*const u16, *mut u32) -> u32;
    type Info = unsafe extern "system" fn(*const u16, u32, u32, *mut u8) -> i32;
    type Query = unsafe extern "system" fn(*const u8, *const u16, *mut *mut u16, *mut u32) -> i32;
    let size: Size = unsafe { std::mem::transmute(crate::shell::sys32("version.dll", c"GetFileVersionInfoSizeW")?) };
    let info: Info = unsafe { std::mem::transmute(crate::shell::sys32("version.dll", c"GetFileVersionInfoW")?) };
    let query: Query = unsafe { std::mem::transmute(crate::shell::sys32("version.dll", c"VerQueryValueW")?) };
    let path = crate::util::wide(exe);
    unsafe {
        let n = size(path.as_ptr(), std::ptr::null_mut());
        if n == 0 || n > 4 << 20 {
            return None;
        }
        let mut buf = vec![0u8; n as usize];
        if info(path.as_ptr(), 0, n, buf.as_mut_ptr()) == 0 {
            return None;
        }
        // Sprache/Codepage der ersten Übersetzung, sonst Englisch/Unicode
        let mut langs: Vec<(u16, u16)> = Vec::new();
        let mut p: *mut u16 = std::ptr::null_mut();
        let mut len = 0u32;
        if query(buf.as_ptr(), crate::util::wide("\\VarFileInfo\\Translation").as_ptr(), &mut p, &mut len) != 0 && !p.is_null() && len >= 4 {
            for i in 0..(len as usize / 4).min(4) {
                langs.push((*p.add(i * 2), *p.add(i * 2 + 1)));
            }
        }
        langs.extend([(0x0409, 0x04B0), (0x0409, 0x04E4), (0x0000, 0x04B0)]);
        for key in ["ProductName", "FileDescription"] {
            for (l, c) in &langs {
                let q = crate::util::wide(&format!("\\StringFileInfo\\{l:04x}{c:04x}\\{key}"));
                let mut v: *mut u16 = std::ptr::null_mut();
                let mut vl = 0u32;
                if query(buf.as_ptr(), q.as_ptr(), &mut v, &mut vl) != 0 && !v.is_null() && vl > 1 {
                    let sl = std::slice::from_raw_parts(v, (vl as usize).min(256));
                    let s = String::from_utf16_lossy(crate::util::trim_nul(sl));
                    let s = s.trim();
                    if !s.is_empty() {
                        return Some(s.to_string());
                    }
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let none = |_: &str| None;
        assert_eq!(game_name(r"C:\Epic\FortniteGame\Binaries\Win64\FortniteClient-Win64-Shipping.exe", "Fortnite", none), "Fortnite");
        assert_eq!(game_name(r"C:\x\r5apex.exe", "", none), "Apex Legends");
        assert_eq!(game_name(r"C:\x\javaw.exe", "Minecraft* 1.21.4 - Einzelspieler", none), "Minecraft");
        assert_eq!(game_name(r"C:\x\Minecraft.Windows.exe", "", none), "Minecraft");
        assert_eq!(game_name(r"C:\x\SomeGame-Win64-Shipping.exe", "", none), "SomeGame");
        assert_eq!(game_name(r"C:\x\Cool_x64.exe", "", |_| Some("Unreal Engine".into())), "Cool");
        assert_eq!(game_name(r"C:\x\hl.exe", "", |_| Some("Super Game™ 2".into())), "Super Game 2");
        assert_eq!(game_name(r"C:\x\..exe", "", none), "Clip");
        assert_eq!(clean("..\\..\\evil<>|"), "evil");
        assert_eq!(clean("CON"), "CON_");
        assert_eq!(clean("com1.txt"), "com1.txt_");
        assert_eq!(clean("Baldur's Gate 3 "), "Baldur's Gate 3");
        assert_eq!(clean(&"a".repeat(80)).len(), 40);
    }
}
