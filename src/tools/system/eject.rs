//! Eject All Disks: finds disks that can be unplugged and makes that safe.

use std::collections::HashSet;

use anyhow::{Result, anyhow, bail};
use serde::Deserialize;

use super::rows::{Act, Action, Loaded, Outcome, Page, Row, Source, Totals, run};
use crate::format;

pub struct Eject;

#[derive(Deserialize)]
struct Listing {
    blockdevices: Vec<Block>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Block {
    path: String,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    rm: bool,
    hotplug: bool,
    tran: Option<String>,
    size: u64,
    label: Option<String>,
    mountpoints: Vec<Option<String>>,
    model: Option<String>,
    uuid: Option<String>,
    fstype: Option<String>,
    children: Vec<Block>,
}

impl Block {
    /// This device and everything on it, deepest first.
    fn all(&self) -> Vec<&Block> {
        self.children.iter().flat_map(Block::all).chain([self]).collect()
    }

    fn mounts(&self) -> impl Iterator<Item = &str> {
        self.mountpoints.iter().flatten().map(String::as_str)
    }
}

/// Where the desktop mounts things people plug in.
fn is_guest_mount(path: &str) -> bool {
    ["/run/media/", "/media/", "/mnt/"].iter().any(|root| path.starts_with(root)) || path == "/mnt"
}

/// Disks, cards and disk images that are safe to offer. Anything the system runs from is left out.
fn removable(listing: &Listing) -> Vec<&Block> {
    // A file system can span disks, and only one of them shows where it is mounted. ZFS shows none.
    let in_use: HashSet<&str> = listing
        .blockdevices
        .iter()
        .flat_map(Block::all)
        .filter(|block| block.mounts().any(|path| !is_guest_mount(path)))
        .filter_map(|block| block.uuid.as_deref())
        .collect();
    listing
        .blockdevices
        .iter()
        .filter(|disk| {
            let all = disk.all();
            let system = all.iter().any(|block| block.mounts().any(|path| !is_guest_mount(path)) || block.uuid.as_deref().is_some_and(|uuid| in_use.contains(uuid)) || block.fstype.as_deref() == Some("zfs_member"));
            let mounted = all.iter().any(|block| block.mounts().next().is_some());
            let plugged = match disk.kind.as_str() {
                // Built-in flash also calls itself hot-pluggable, but has boot areas cards don't have.
                "disk" if disk.name.contains("boot") || disk.name.ends_with("rpmb") => false,
                "disk" => disk.rm || disk.tran.as_deref() == Some("usb") || (disk.hotplug && disk.name.starts_with("mmcblk") && !listing.blockdevices.iter().any(|other| other.name == format!("{}boot0", disk.name))),
                "loop" => mounted,
                _ => false,
            };
            plugged && !system && disk.size > 0
        })
        .collect()
}

fn read(json: &str) -> Result<Listing> {
    Ok(serde_json::from_str(json)?)
}

fn listing() -> Result<Listing> {
    read(&run("lsblk", &["-J", "-b", "-o", "NAME,PATH,TYPE,RM,HOTPLUG,TRAN,SIZE,LABEL,MOUNTPOINTS,MODEL,UUID,FSTYPE"])?)
}

fn title(disk: &Block) -> String {
    let labels: Vec<&str> = disk.all().into_iter().filter_map(|block| block.label.as_deref()).filter(|label| !label.is_empty()).collect();
    let image = std::fs::read_to_string(format!("/sys/block/{}/loop/backing_file", disk.name)).ok().map(|path| format::file_name(path.trim_end().as_ref()));
    let model = disk.model.as_deref().map(str::trim).filter(|model| !model.is_empty());
    match (labels.is_empty(), image) {
        (false, _) => labels.join(", "),
        (_, Some(image)) => image,
        _ => model.unwrap_or(&disk.path).to_string(),
    }
}

/// Unmounts everything on a disk and turns it off. The text says how far it got.
fn eject(disk: &Block) -> Result<String> {
    let name = title(disk);
    for block in disk.all() {
        if block.mounts().next().is_some() {
            run("udisksctl", &["unmount", "-b", &block.path]).map_err(|err| {
                let text = err.to_string();
                if text.contains("busy") { anyhow!("{name} is still in use. Close the files and apps using it, then try again.") } else { anyhow!("Could not unmount {name}. {text}") }
            })?;
        }
        if block.fstype.as_deref() == Some("crypto_LUKS") && !block.children.is_empty() {
            run("udisksctl", &["lock", "-b", &block.path])?;
        }
    }
    if disk.kind == "loop" {
        // Most images let go of themselves once unmounted.
        let _ = run("udisksctl", &["loop-delete", "-b", &disk.path]);
        return Ok(format!("{name} is closed"));
    }
    // Card slots can't be turned off. With nothing mounted, the card is safe to pull.
    match run("udisksctl", &["power-off", "-b", &disk.path]) {
        Ok(_) => Ok(format!("{name} is off. You can unplug it.")),
        Err(_) => Ok(format!("{name} is unmounted. You can take it out.")),
    }
}

impl Source for Eject {
    fn page(&self) -> Page {
        Page {
            about_title: "Before you unplug",
            about: "Ejecting writes out anything still waiting, closes the disk and turns it off when it can. Disks your system runs from are never listed. A disk that is still in use stays connected and says so.",
            empty: ("usb", "Nothing to eject", "USB drives, memory cards and open disk images show up here."),
            busy: "Looking…",
            search: None,
            choose: None,
        }
    }

    fn load(&self) -> Result<Loaded> {
        let listing = listing()?;
        let disks = removable(&listing);
        let rows = disks
            .iter()
            .map(|disk| {
                let mounts: Vec<&str> = disk.all().into_iter().flat_map(Block::mounts).collect();
                let place = if mounts.is_empty() { "Not mounted".to_string() } else { mounts.join(", ") };
                let icon = match disk.kind.as_str() {
                    "loop" => "disc",
                    _ if disk.name.starts_with("mmcblk") => "memory-stick",
                    _ => "usb",
                };
                let what = disk.model.as_deref().map(str::trim).filter(|model| !model.is_empty()).map(|model| format!("{model} · ")).unwrap_or_default();
                Row::new(&disk.path, icon, title(disk), format!("{what}{place}")).value(format::size(disk.size)).action(Action::new("eject", "Eject"))
            })
            .collect();
        let totals = Totals {
            title: "Connected".into(),
            number: disks.len().to_string(),
            unit: if disks.len() == 1 { "disk" } else { "disks" }.into(),
            note: if disks.is_empty() { "Nothing needs ejecting." } else { "Copying has to be finished before you eject." }.into(),
            actions: vec![Action::new("all", "Eject All").main().enabled(!disks.is_empty())],
        };
        Ok(Loaded { rows, totals, ..Loaded::default() })
    }

    fn act(&self, row: &str, _: Act) -> Result<Outcome> {
        // Looks again, so a disk that changed since the list was made is judged afresh.
        let listing = listing()?;
        let disks: Vec<&Block> = removable(&listing).into_iter().filter(|disk| row.is_empty() || disk.path == row).collect();
        if disks.is_empty() {
            bail!("That disk is already gone");
        }
        let (mut done, mut problems) = (Vec::new(), Vec::new());
        for disk in disks {
            match eject(disk) {
                Ok(text) => done.push(text),
                Err(err) => problems.push(err.to_string()),
            }
        }
        if !problems.is_empty() {
            let rest = if done.is_empty() { String::new() } else { format!(" {} ejected.", format::count(done.len(), "other disk")) };
            bail!("{}{rest}", problems.join(" "));
        }
        Ok(Outcome::Done(if done.len() == 1 { done.remove(0) } else { format!("{} are safe to unplug", format::count(done.len(), "disk")) }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_offers_system_disks() {
        let json = r#"{"blockdevices":[
            {"name":"sda","path":"/dev/sda","type":"disk","rm":false,"hotplug":false,"tran":"sata","size":1000,"mountpoints":[]},
            {"name":"sdb","path":"/dev/sdb","type":"disk","rm":true,"hotplug":true,"tran":"usb","size":1000,"mountpoints":[],"children":[
                {"name":"sdb1","path":"/dev/sdb1","type":"part","rm":true,"size":900,"label":"TRIP","mountpoints":["/run/media/ana/TRIP"]}]},
            {"name":"sdc","path":"/dev/sdc","type":"disk","rm":true,"hotplug":true,"tran":"usb","size":1000,"mountpoints":[],"children":[
                {"name":"sdc1","path":"/dev/sdc1","type":"part","size":900,"mountpoints":[],"children":[
                    {"name":"root","path":"/dev/mapper/root","type":"crypt","size":900,"uuid":"aaaa","mountpoints":["/"]}]}]},
            {"name":"sdd","path":"/dev/sdd","type":"disk","rm":true,"hotplug":true,"tran":"usb","size":1000,"uuid":"aaaa","fstype":"btrfs","mountpoints":[null]},
            {"name":"sde","path":"/dev/sde","type":"disk","rm":true,"hotplug":true,"tran":"usb","size":0,"mountpoints":[null]},
            {"name":"loop0","path":"/dev/loop0","type":"loop","size":50,"mountpoints":["/snap/core/1"]},
            {"name":"loop1","path":"/dev/loop1","type":"loop","size":50,"label":"SETUP","mountpoints":["/run/media/ana/SETUP"]},
            {"name":"mmcblk0","path":"/dev/mmcblk0","type":"disk","hotplug":true,"size":50,"mountpoints":[]},
            {"name":"mmcblk0boot0","path":"/dev/mmcblk0boot0","type":"disk","hotplug":true,"size":50,"mountpoints":[]},
            {"name":"zram0","path":"/dev/zram0","type":"disk","size":50,"mountpoints":["[SWAP]"]}]}"#;
        let listing = read(json).unwrap();
        let found: Vec<&str> = removable(&listing).iter().map(|disk| disk.path.as_str()).collect();
        assert_eq!(found, ["/dev/sdb", "/dev/loop1"]);
    }
}
