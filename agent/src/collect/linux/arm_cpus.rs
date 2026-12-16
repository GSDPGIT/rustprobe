//! Compact ARM MIDR (`CPU implementer` / `CPU part`) decoder for `/proc/cpuinfo`.

// Decode the MIDR pair directly. Unknown or malformed parts retain the
// implementer's label, but an unknown implementer contributes no core.
fn core_name(implementer: u32, part: Option<u32>) -> Option<&'static str> {
    let name = match (implementer, part) {
        (0x41, Some(0xd02)) => "Cortex-A34",
        (0x41, Some(0xd03)) => "Cortex-A53",
        (0x41, Some(0xd04)) => "Cortex-A35",
        (0x41, Some(0xd05)) => "Cortex-A55",
        (0x41, Some(0xd06)) => "Cortex-A65",
        (0x41, Some(0xd07)) => "Cortex-A57",
        (0x41, Some(0xd08)) => "Cortex-A72",
        (0x41, Some(0xd09)) => "Cortex-A73",
        (0x41, Some(0xd0a)) => "Cortex-A75",
        (0x41, Some(0xd0b)) => "Cortex-A76",
        (0x41, Some(0xd0c)) => "Neoverse-N1",
        (0x41, Some(0xd0d)) => "Cortex-A77",
        (0x41, Some(0xd0e)) => "Cortex-A76AE",
        (0x41, Some(0xd40)) => "Neoverse-V1",
        (0x41, Some(0xd41)) => "Cortex-A78",
        (0x41, Some(0xd42)) => "Cortex-A78AE",
        (0x41, Some(0xd43)) => "Cortex-A65AE",
        (0x41, Some(0xd44)) => "Cortex-X1",
        (0x41, Some(0xd46)) => "Cortex-A510",
        (0x41, Some(0xd47)) => "Cortex-A710",
        (0x41, Some(0xd48)) => "Cortex-X2",
        (0x41, Some(0xd49)) => "Neoverse-N2",
        (0x41, Some(0xd4a)) => "Neoverse-E1",
        (0x41, Some(0xd4b)) => "Cortex-A78C",
        (0x41, Some(0xd4c)) => "Cortex-X1C",
        (0x41, Some(0xd4d)) => "Cortex-A715",
        (0x41, Some(0xd4e)) => "Cortex-X3",
        (0x41, Some(0xd4f)) => "Neoverse-V2",
        (0x41, Some(0xd80)) => "Cortex-A520",
        (0x41, Some(0xd81)) => "Cortex-A720",
        (0x41, Some(0xd82)) => "Cortex-X4",
        (0x41, Some(0xd83)) => "Neoverse-V3AE",
        (0x41, Some(0xd84)) => "Neoverse-V3",
        (0x41, Some(0xd85)) => "Cortex-X925",
        (0x41, Some(0xd87)) => "Cortex-A725",
        (0x41, Some(0xd88)) => "Cortex-A520AE",
        (0x41, Some(0xd89)) => "Cortex-A720AE",
        (0x41, Some(0xd8a)) => "C1-Nano",
        (0x41, Some(0xd8b)) => "C1-Pro",
        (0x41, Some(0xd8c)) => "C1-Ultra",
        (0x41, Some(0xd8e)) => "Neoverse-N3",
        (0x41, Some(0xd8f)) => "Cortex-A320",
        (0x41, Some(0xd90)) => "C1-Premium",
        (0x41, _) => "ARM",
        (0x42, Some(0x100)) => "Brahma-B53",
        (0x42, Some(0x516)) => "ThunderX2",
        (0x42, _) => "Broadcom",
        (0x43, Some(0x0a0)) => "ThunderX",
        (0x43, Some(0x0a1)) => "ThunderX-88XX",
        (0x43, Some(0x0a2)) => "ThunderX-81XX",
        (0x43, Some(0x0a3)) => "ThunderX-83XX",
        (0x43, Some(0x0af)) => "ThunderX2-99xx",
        (0x43, Some(0x0b0)) => "OcteonTX2",
        (0x43, Some(0x0b1)) => "OcteonTX2-98XX",
        (0x43, Some(0x0b2)) => "OcteonTX2-96XX",
        (0x43, Some(0x0b3)) => "OcteonTX2-95XX",
        (0x43, Some(0x0b4)) => "OcteonTX2-95XXN",
        (0x43, Some(0x0b5)) => "OcteonTX2-95XXMM",
        (0x43, Some(0x0b6)) => "OcteonTX2-95XXO",
        (0x43, Some(0x0b8)) => "ThunderX3-T110",
        (0x43, _) => "Cavium",
        (0x46, Some(0x001)) => "A64FX",
        (0x46, Some(0x003)) => "MONAKA",
        (0x46, _) => "FUJITSU",
        (0x48, Some(0xd01 | 0xd02 | 0xd03 | 0xd22)) => "Kunpeng-920",
        (0x48, Some(0xd06)) => "Kunpeng-950",
        (0x48, Some(0xd40)) => "Cortex-A76",
        (0x48, Some(0xd41)) => "Cortex-A77",
        (0x48, _) => "HiSilicon",
        (0x4e, Some(0x000)) => "Denver",
        (0x4e, Some(0x003)) => "Denver-2",
        (0x4e, Some(0x004)) => "Carmel",
        (0x4e, Some(0x010)) => "Olympus",
        (0x4e, _) => "NVIDIA",
        (0x50, Some(0x000)) => "X-Gene",
        (0x50, _) => "APM",
        (0x51, Some(0x001)) => "Oryon",
        (0x51, Some(0x002)) => "Oryon-2",
        (0x51, Some(0x201 | 0x205 | 0x211)) => "Kryo",
        (0x51, Some(0x800)) => "Falkor-V1/Kryo",
        (0x51, Some(0x801)) => "Kryo-V2",
        (0x51, Some(0x802)) => "Kryo-3XX-Gold",
        (0x51, Some(0x803)) => "Kryo-3XX-Silver",
        (0x51, Some(0x804)) => "Kryo-4XX-Gold",
        (0x51, Some(0x805)) => "Kryo-4XX-Silver",
        (0x51, Some(0xc00)) => "Falkor",
        (0x51, Some(0xc01)) => "Saphira",
        (0x51, _) => "Qualcomm",
        (0x53, Some(0x001)) => "exynos-m1",
        (0x53, Some(0x002)) => "exynos-m3",
        (0x53, Some(0x003)) => "exynos-m4",
        (0x53, Some(0x004)) => "exynos-m5",
        (0x53, _) => "Samsung",
        (0x61, Some(0x022)) => "Icestorm-M1",
        (0x61, Some(0x023)) => "Firestorm-M1",
        (0x61, Some(0x024)) => "Icestorm-M1-Pro",
        (0x61, Some(0x025)) => "Firestorm-M1-Pro",
        (0x61, Some(0x028)) => "Icestorm-M1-Max",
        (0x61, Some(0x029)) => "Firestorm-M1-Max",
        (0x61, Some(0x032)) => "Blizzard-M2",
        (0x61, Some(0x033)) => "Avalanche-M2",
        (0x61, Some(0x034)) => "Blizzard-M2-Pro",
        (0x61, Some(0x035)) => "Avalanche-M2-Pro",
        (0x61, Some(0x038)) => "Blizzard-M2-Max",
        (0x61, Some(0x039)) => "Avalanche-M2-Max",
        (0x61, _) => "Apple",
        (0x6d, Some(0xd49)) => "Azure-Cobalt-100",
        (0x6d, _) => "Microsoft",
        (0x70, Some(0x303)) => "FTC310",
        (0x70, Some(0x660)) => "FTC660",
        (0x70, Some(0x661)) => "FTC661",
        (0x70, Some(0x662)) => "FTC662",
        (0x70, Some(0x663)) => "FTC663",
        (0x70, Some(0x664)) => "FTC664",
        (0x70, Some(0x862)) => "FTC862",
        (0x70, _) => "Phytium",
        (0xc0, Some(0xac3)) => "Ampere-1",
        (0xc0, Some(0xac4)) => "Ampere-1a",
        (0xc0, _) => "Ampere",
        _ => return None,
    };
    Some(name)
}

fn parse_hex_field(value: &str) -> Option<u32> {
    let raw = value.trim();
    let digits = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")).unwrap_or(raw);
    u32::from_str_radix(digits, 16).ok()
}

pub(super) fn decode_arm_cpu(cpuinfo_text: &str) -> Option<String> {
    // Every part belongs to the most recently declared implementer.
    let mut implementer = None;
    let mut cores = Vec::new();
    let entries = cpuinfo_text.lines().filter_map(|line| line.split_once(':'));
    for (field, raw) in entries {
        let field = field.trim();
        if field == "CPU implementer" {
            implementer = parse_hex_field(raw);
        } else if field == "CPU part" {
            let part = implementer.and_then(|id| core_name(id, parse_hex_field(raw)));
            if let Some(label) = part.filter(|name| !cores.contains(name)) {
                cores.push(label);
            }
        }
    }
    (!cores.is_empty()).then(|| cores.join("/"))
}
