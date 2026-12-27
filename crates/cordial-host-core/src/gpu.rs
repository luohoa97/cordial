//! Naming one graphics card (#536, ADR-093): how `shell.json` and `CORDIAL_GPU`
//! say which one, how it is found again, and a list of the cards that does not
//! wake a sleeping one.

use std::path::Path;

/// `10de:2882@0000:01:00.0`, or without the address for a device that reports
/// none.
pub fn id(vendor: u32, device: u32, pci: Option<&str>) -> String {
    let model = format!("{vendor:04x}:{device:04x}");
    match pci {
        Some(at) => format!("{model}@{at}"),
        None => model,
    }
}

/// Which of `cards`, each `(vendor, device, PCI address)`, the stored `choice`
/// means.
///
/// The address is what tells two identical cards apart. Without an exact match, a
/// model that is there exactly once is still that card: bus numbers move when
/// hardware is added, and not every driver reports one.
pub fn pick<'a>(choice: &str, cards: impl IntoIterator<Item = (u32, u32, Option<&'a str>)>) -> Option<usize> {
    let (model, at) = choice.split_once('@').map_or((choice, None), |(model, at)| (model, Some(at)));
    let of_model: Vec<(usize, Option<&str>)> = cards
        .into_iter()
        .enumerate()
        .filter(|(_, (vendor, device, _))| id(*vendor, *device, None) == model)
        .map(|(i, (_, _, pci))| (i, pci))
        .collect();
    let exact = of_model.iter().find(|(_, pci)| at.is_some() && *pci == at).map(|&(i, _)| i);
    exact.or(match of_model[..] {
        [(i, _)] => Some(i),
        _ => None,
    })
}

/// A display adapter as sysfs lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub vendor: u32,
    pub device: u32,
    /// `0000:01:00.0`.
    pub pci: String,
    /// The kernel driver bound to it.
    pub driver: Option<String>,
}

/// The PCI display adapters of this machine. Reading these files does not wake a
/// card that is asleep, which starting Vulkan can.
///
/// ponytail: PCI only, so a GPU on another bus (most ARM boards) is not listed.
/// Such a board has one.
pub fn cards() -> Vec<Card> {
    cards_in(Path::new("/sys/bus/pci/devices"))
}

fn cards_in(dir: &Path) -> Vec<Card> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut cards: Vec<Card> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let hex = |name: &str| {
                let text = std::fs::read_to_string(path.join(name)).ok()?;
                u32::from_str_radix(text.trim().trim_start_matches("0x"), 16).ok()
            };
            // Class 0x03 is a display controller. A hybrid laptop's discrete
            // card is often 0x0302, not the 0x0300 of a VGA device.
            if hex("class")? >> 16 != 0x03 {
                return None;
            }
            let driver = std::fs::read_link(path.join("driver")).ok();
            Some(Card {
                vendor: hex("vendor")?,
                device: hex("device")?,
                pci: entry.file_name().to_string_lossy().into_owned(),
                driver: driver.and_then(|d| Some(d.file_name()?.to_string_lossy().into_owned())),
            })
        })
        .collect();
    cards.sort_by(|a, b| a.pci.cmp(&b.pci));
    cards
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTEL: (u32, u32, Option<&str>) = (0x8086, 0xa7a0, Some("0000:00:02.0"));
    const FIRST: (u32, u32, Option<&str>) = (0x10de, 0x2882, Some("0000:01:00.0"));
    const SECOND: (u32, u32, Option<&str>) = (0x10de, 0x2882, Some("0000:02:00.0"));

    #[test]
    fn identical_cards_are_told_apart_by_their_address() {
        let cards = [INTEL, FIRST, SECOND];
        assert_eq!(pick(&id(SECOND.0, SECOND.1, SECOND.2), cards), Some(2));
        assert_eq!(pick("10de:2882@0000:01:00.0", cards), Some(1));
        // Neither address: guessing between the two would be worse than not.
        assert_eq!(pick("10de:2882@0000:09:00.0", cards), None);
        assert_eq!(pick("10de:2882", cards), None);
    }

    #[test]
    fn a_card_that_moved_is_found_and_one_that_is_gone_is_not() {
        assert_eq!(pick("10de:2882@0000:09:00.0", [INTEL, FIRST]), Some(1));
        assert_eq!(pick("10de:2882@0000:01:00.0", [INTEL]), None);
        assert_eq!(pick("8086:a7a0", [INTEL, FIRST]), Some(0));
        assert_eq!(pick("nonsense", [INTEL]), None);
    }

    #[test]
    fn only_display_adapters_are_listed() {
        let dir = tempfile::tempdir().unwrap();
        for (address, class, vendor, device) in [
            ("0000:00:1f.3", "0x040300", "0x8086", "0x51ca"),
            ("0000:01:00.0", "0x030200", "0x10de", "0x2882"),
            ("0000:00:02.0", "0x030000", "0x8086", "0xa7a0"),
        ] {
            let at = dir.path().join(address);
            std::fs::create_dir(&at).unwrap();
            for (name, text) in [("class", class), ("vendor", vendor), ("device", device)] {
                std::fs::write(at.join(name), format!("{text}\n")).unwrap();
            }
        }
        std::os::unix::fs::symlink("/sys/bus/pci/drivers/nvidia", dir.path().join("0000:01:00.0/driver")).unwrap();
        let found = cards_in(dir.path());
        assert_eq!(found.iter().map(|c| c.pci.as_str()).collect::<Vec<_>>(), ["0000:00:02.0", "0000:01:00.0"]);
        assert_eq!((found[1].vendor, found[1].device, found[1].driver.as_deref()), (0x10de, 0x2882, Some("nvidia")));
        assert_eq!(found[0].driver, None);
    }
}
