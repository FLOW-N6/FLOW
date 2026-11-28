//! Evaluate the output of `diskutil` (macOS) (ADR 0061): `diskutil list -plist` and
//! `diskutil info -plist <id>` → device tree (`Storage`). The conversion only works on already
//! loaded plists and is therefore tested under Linux too; only [`run`] calls `diskutil`.
//!
//! Tree: physical disks (`/dev/rdiskN`) with their partitions (`/dev/rdiskNsM`). An
//! APFS container (synthesized disk with `APFSPhysicalStores`) on exactly one physical
//! store hangs below that partition, its volumes below it. Containers across several stores
//! (Fusion Drive) are compound volumes in `Storage::groups` with the stores in `members`.
//! AppleRAID sets and CoreStorage volumes (`diskutil appleRAID list`, `diskutil cs list/info`)
//! follow the same rule; their plist keys are not verified against real macOS output.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use crate::source::{Device, SourceInfo, Storage};
use plist::{Dictionary, Value};
use std::collections::HashMap;

/// Mount points the running macOS is on (system snapshot and data volume).
pub const SYSTEM_MOUNTS: [&str; 2] = ["/", "/System/Volumes/Data"];

/// Note for devices this program is not allowed to read.
pub const NOTE_ROOT: &str =
    "Readable only as root (sudo) – and with Full Disk Access for the Terminal or FLOW.";

/// Runs `diskutil <args>` and reads the plist output.
#[cfg(target_os = "macos")]
pub fn run(args: &[&str]) -> Option<Value> {
    let out = std::process::Command::new("/usr/sbin/diskutil")
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Value::from_reader(std::io::Cursor::new(out.stdout)).ok()
}

/// `diskutil info -plist <id>` as a dictionary.
#[cfg(target_os = "macos")]
pub fn info(id: &str) -> Option<Dictionary> {
    run(&["info", "-plist", id])?.into_dictionary()
}

fn st<'a>(d: &'a Dictionary, k: &str) -> Option<&'a str> {
    d.get(k)?
        .as_string()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn flag(d: &Dictionary, k: &str) -> Option<bool> {
    d.get(k)?.as_boolean()
}

fn num(d: &Dictionary, k: &str) -> Option<u64> {
    d.get(k)?.as_unsigned_integer()
}

fn dicts<'a>(d: &'a Dictionary, k: &str) -> impl Iterator<Item = &'a Dictionary> {
    d.get(k)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_dictionary)
}

/// Device path for reading: the raw device `/dev/rdiskN…` (without buffer cache, faster).
pub fn raw_path(id: &str) -> String {
    format!("/dev/r{id}")
}

/// Identifier without `/dev/` and `r` (`/dev/rdisk3s1` → `disk3s1`); `None` if it is not a `disk…`.
pub fn disk_id(s: &str) -> Option<String> {
    let s = s.strip_prefix("/dev/").unwrap_or(s);
    let s = s
        .strip_prefix('r')
        .filter(|r| r.starts_with("disk"))
        .unwrap_or(s);
    s.starts_with("disk").then(|| s.to_string())
}

/// Whole disk for an identifier (`disk3s1s1` → `disk3`).
pub fn whole_disk_of(s: &str) -> Option<String> {
    let id = disk_id(s)?;
    let digits: String = id["disk".len()..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    (!digits.is_empty()).then(|| format!("disk{digits}"))
}

/// Physical stores of an APFS container (`diskutil list`: `DeviceIdentifier`,
/// `diskutil info`: `APFSPhysicalStore`).
pub fn physical_stores(d: &Dictionary) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for v in d
        .get("APFSPhysicalStores")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let id = match v {
            Value::String(s) => Some(s.trim()),
            Value::Dictionary(e) => {
                st(e, "DeviceIdentifier").or_else(|| st(e, "APFSPhysicalStore"))
            }
            _ => None,
        };
        if let Some(id) = id.and_then(disk_id)
            && !out.contains(&id)
        {
            out.push(id);
        }
    }
    out
}

/// File system in Linux/udev spelling (`apfs`, `vfat`, `exfat`, `ntfs`, `hfsplus`).
fn filesystem(content: Option<&str>, fstype: Option<&str>) -> Option<String> {
    if let Some(t) = fstype {
        return Some(
            match t.to_ascii_lowercase().as_str() {
                "msdos" => "vfat",
                "hfs" => "hfsplus",
                other => return Some(other.to_string()),
            }
            .to_string(),
        );
    }
    let fs = match content? {
        "Apple_APFS" | "Apple_APFS_ISC" | "Apple_APFS_Recovery" => "apfs",
        "Apple_HFS" | "Apple_HFSX" => "hfsplus",
        "EFI" | "DOS_FAT_32" | "DOS_FAT_16" | "DOS_FAT_12" | "Windows_FAT_32"
        | "Windows_FAT_16" => "vfat",
        "ExFAT" => "exfat",
        "Apple_CoreStorage" => "corestorage",
        "Apple_RAID" => "appleraid",
        _ => return None,
    };
    Some(fs.to_string())
}

/// Mount points of an entry, including mounted snapshots (the system volume is mounted as a
/// sealed snapshot at `/`).
fn mounts(d: &Dictionary) -> Vec<String> {
    let mut out: Vec<String> = st(d, "MountPoint")
        .map(str::to_string)
        .into_iter()
        .collect();
    for s in dicts(d, "MountedSnapshots") {
        if let Some(m) = st(s, "SnapshotMountPoint")
            && !out.iter().any(|x| x == m)
        {
            out.push(m.to_string());
        }
    }
    out
}

/// Takes device data from `diskutil info` (model, bus, removable, write protection,
/// sector size, file system, label, mount points).
pub fn apply_info(info: &mut SourceInfo, d: &Dictionary) {
    if let Some(m) = st(d, "MediaName").or_else(|| st(d, "IORegistryEntryName")) {
        info.model = Some(m.to_string());
    }
    if let Some(b) = st(d, "BusProtocol") {
        info.bus = Some(b.to_string());
    }
    if ["Removable", "RemovableMedia", "Ejectable"]
        .iter()
        .any(|k| flag(d, k) == Some(true))
    {
        info.removable = true;
    }
    if let Some(w) = flag(d, "WritableMedia") {
        info.read_only = Some(!w);
    }
    if let Some(bs) = num(d, "DeviceBlockSize").filter(|b| *b > 0) {
        info.sector_size = bs as u32;
    }
    if info.size == 0 {
        info.size = num(d, "TotalSize").or_else(|| num(d, "Size")).unwrap_or(0);
    }
    if let Some(fs) = filesystem(None, st(d, "FilesystemType")) {
        info.filesystem = Some(fs);
    }
    if let Some(l) = st(d, "VolumeName") {
        info.label = Some(l.to_string());
    }
    for m in mounts(d) {
        if !info.mounts.contains(&m) {
            info.mounts.push(m);
        }
    }
}

/// Partition or file system directly on the disk from an entry of `diskutil list`.
fn volume_entry(e: &Dictionary, kind: &str, sector: u32) -> SourceInfo {
    let id = st(e, "DeviceIdentifier").unwrap_or_default();
    SourceInfo {
        path: raw_path(id),
        kind: kind.into(),
        size: num(e, "Size").unwrap_or(0),
        sector_size: sector,
        filesystem: filesystem(st(e, "Content"), None),
        label: st(e, "VolumeName").map(str::to_string),
        mounts: mounts(e),
        ..SourceInfo::default()
    }
}

/// Identifiers for which `diskutil info` is needed: whole disks and partitions.
pub fn info_ids(list: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(l) = list.as_dictionary() else {
        return out;
    };
    for e in dicts(l, "AllDisksAndPartitions") {
        if let Some(id) = st(e, "DeviceIdentifier") {
            out.push(id.to_string());
        }
        for p in dicts(e, "Partitions") {
            if let Some(id) = st(p, "DeviceIdentifier") {
                out.push(id.to_string());
            }
        }
    }
    out
}

/// First existing text under several possible keys (the keys of `diskutil
/// appleRAID`/`cs` are not verified against real output, hence tolerant).
fn st_any<'a>(d: &'a Dictionary, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| st(d, k))
}

fn dicts_any<'a>(d: &'a Dictionary, keys: &[&str]) -> Vec<&'a Dictionary> {
    keys.iter()
        .map(|k| dicts(d, k).collect::<Vec<_>>())
        .find(|v| !v.is_empty())
        .unwrap_or_default()
}

/// Values of an array: texts directly, dictionaries via one of the keys.
fn ids_any(d: &Dictionary, keys: &[&str], inner: &[&str]) -> Vec<String> {
    for k in keys {
        let Some(a) = d.get(k).and_then(Value::as_array) else {
            continue;
        };
        let v: Vec<String> = a
            .iter()
            .filter_map(|x| match x {
                Value::String(s) => Some(s.trim().to_string()),
                Value::Dictionary(e) => st_any(e, inner).map(str::to_string),
                _ => None,
            })
            .filter(|s| !s.is_empty())
            .collect();
        if !v.is_empty() {
            return v;
        }
    }
    Vec::new()
}

const ID_KEYS: [&str; 5] = [
    "DeviceIdentifier",
    "BSD Name",
    "BSDName",
    "DeviceNode",
    "Device Node",
];

/// Logical device from AppleRAID or CoreStorage: lies on `stores` (identifiers `diskN…`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Virtual {
    pub id: String,
    pub stores: Vec<String>,
    pub model: String,
    pub unlocked: Option<String>,
}

fn push_store(out: &mut Vec<String>, s: &str) {
    if let Some(id) = disk_id(s)
        && !out.contains(&id)
    {
        out.push(id);
    }
}

/// AppleRAID sets from `diskutil appleRAID list -plist`; if the list is missing or the members
/// cannot be resolved, from `diskutil info` (`RAIDMaster`, `RAIDSetMembers`, `RAIDSlice`).
pub fn raid_sets(raid: Option<&Value>, infos: &HashMap<String, Value>) -> Vec<Virtual> {
    let mut out: Vec<Virtual> = Vec::new();
    let level_of = |l: Option<&str>| l.map(|l| format!(" ({l})")).unwrap_or_default();
    if let Some(r) = raid.and_then(Value::as_dictionary) {
        for s in dicts_any(r, &["AppleRAIDSets", "RAIDSets", "Sets"]) {
            let Some(id) = st_any(s, &ID_KEYS).and_then(disk_id) else {
                continue;
            };
            let mut stores = Vec::new();
            for m in ids_any(s, &["Members", "AppleRAIDMembers", "RAIDMembers"], &ID_KEYS) {
                push_store(&mut stores, &m);
            }
            let level = st_any(s, &["Level", "RAIDLevel", "AppleRAIDLevel", "SetLevel"]);
            out.push(Virtual {
                model: format!("AppleRAID {id}{}", level_of(level)),
                id,
                stores,
                unlocked: None,
            });
        }
    }
    // Fallback via `diskutil info`.
    let dict = |k: &String| infos.get(k).and_then(Value::as_dictionary);
    let mut keys: Vec<&String> = infos.keys().collect();
    keys.sort();
    for k in &keys {
        let Some(i) = dict(k) else { continue };
        if flag(i, "RAIDMaster") != Some(true) {
            continue;
        }
        let id = st(i, "DeviceIdentifier")
            .and_then(disk_id)
            .unwrap_or_else(|| (*k).clone());
        if out.iter().any(|v| v.id == id && !v.stores.is_empty()) {
            continue;
        }
        let set_uuid = st_any(i, &["RAIDSetUUID", "AppleRAIDSetUUID"]);
        let members = ids_any(i, &["RAIDSetMembers", "AppleRAIDSetMembers"], &["UUID"]);
        let mut stores = Vec::new();
        for k2 in &keys {
            let Some(m) = dict(k2) else { continue };
            if flag(m, "RAIDSlice") != Some(true) {
                continue;
            }
            let mu = st_any(m, &["RAIDMemberUUID", "AppleRAIDMemberUUID"]);
            let su = st_any(m, &["RAIDSetUUID", "AppleRAIDSetUUID"]);
            if mu.is_some_and(|u| members.iter().any(|x| x.eq_ignore_ascii_case(u)))
                || (set_uuid.is_some() && su == set_uuid)
            {
                push_store(&mut stores, st(m, "DeviceIdentifier").unwrap_or(k2));
            }
        }
        let level = st_any(i, &["RAIDSetLevelType", "RAIDLevel", "RAIDSetLevel"]);
        let v = Virtual {
            model: format!("AppleRAID {id}{}", level_of(level)),
            id: id.clone(),
            stores,
            unlocked: None,
        };
        match out.iter_mut().find(|x| x.id == id) {
            Some(x) => x.stores = v.stores,
            None => out.push(v),
        }
    }
    out.retain(|v| !v.stores.is_empty());
    out
}

/// UUIDs from `diskutil cs list -plist` for which `diskutil cs info -plist <uuid>` is needed
/// (physical and logical volumes).
pub fn cs_uuids(cs: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(c) = cs.as_dictionary() else {
        return out;
    };
    for g in dicts_any(
        c,
        &["CoreStorageLogicalVolumeGroups", "LogicalVolumeGroups"],
    ) {
        out.extend(ids_any(g, &PV_KEYS, &UUID_KEYS));
        for f in dicts_any(g, &LVF_KEYS) {
            out.extend(ids_any(f, &LV_KEYS, &UUID_KEYS));
        }
    }
    out
}

const PV_KEYS: [&str; 2] = ["CoreStoragePhysicalVolumes", "PhysicalVolumes"];
const LVF_KEYS: [&str; 2] = ["CoreStorageLogicalVolumeFamilies", "LogicalVolumeFamilies"];
const LV_KEYS: [&str; 2] = ["CoreStorageLogicalVolumes", "LogicalVolumes"];
const UUID_KEYS: [&str; 3] = [
    "CoreStorageUUID",
    "UUID",
    "MemberOfCoreStorageLogicalVolume",
];

/// Identifier `diskN…` of a CoreStorage object: from the entry itself, from `diskutil cs info`
/// (`cs_infos` by UUID) or from `diskutil info` whose CoreStorage UUID matches.
fn cs_device(
    e: &Dictionary,
    uuid: Option<&str>,
    cs_infos: &HashMap<String, Value>,
    infos: &HashMap<String, Value>,
) -> Option<String> {
    if let Some(id) = st_any(e, &ID_KEYS).and_then(disk_id) {
        return Some(id);
    }
    let uuid = uuid?;
    if let Some(id) = cs_infos
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(uuid))
        .and_then(|(_, v)| v.as_dictionary())
        .and_then(|d| st_any(d, &ID_KEYS))
        .and_then(disk_id)
    {
        return Some(id);
    }
    let mut keys: Vec<&String> = infos.keys().collect();
    keys.sort();
    keys.into_iter().find_map(|k| {
        let d = infos.get(k)?.as_dictionary()?;
        let hit = [
            "CoreStorageLVUUID",
            "CoreStorageLogicalVolumeUUID",
            "CoreStoragePVUUID",
            "CoreStoragePhysicalVolumeUUID",
            "CoreStorageUUID",
        ]
        .iter()
        .any(|key| st(d, key).is_some_and(|u| u.eq_ignore_ascii_case(uuid)));
        hit.then(|| {
            st(d, "DeviceIdentifier")
                .and_then(disk_id)
                .unwrap_or(k.clone())
        })
    })
}

/// CoreStorage volumes from `diskutil cs list -plist` (`cs`) with `diskutil cs info` per UUID
/// (`cs_infos`) and `diskutil info` per identifier (`infos`).
pub fn cs_volumes(
    cs: &Value,
    cs_infos: &HashMap<String, Value>,
    infos: &HashMap<String, Value>,
) -> Vec<Virtual> {
    let mut out = Vec::new();
    let Some(c) = cs.as_dictionary() else {
        return out;
    };
    let cs_info = |u: Option<&str>| {
        u.and_then(|u| {
            cs_infos
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(u))
                .and_then(|(_, v)| v.as_dictionary())
        })
    };
    for g in dicts_any(
        c,
        &["CoreStorageLogicalVolumeGroups", "LogicalVolumeGroups"],
    ) {
        let mut stores = Vec::new();
        for pv in g
            .get(PV_KEYS[0])
            .or_else(|| g.get(PV_KEYS[1]))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let id = match pv {
                Value::String(u) => cs_device(&Dictionary::new(), Some(u.trim()), cs_infos, infos),
                Value::Dictionary(e) => cs_device(e, st_any(e, &UUID_KEYS), cs_infos, infos),
                _ => None,
            };
            if let Some(id) = id {
                push_store(&mut stores, &id);
            }
        }
        if stores.is_empty() {
            continue;
        }
        for f in dicts_any(g, &LVF_KEYS) {
            let enc_type = st_any(
                f,
                &[
                    "CoreStorageLogicalVolumeFamilyEncryptionType",
                    "EncryptionType",
                ],
            )
            .filter(|t| !t.eq_ignore_ascii_case("none"));
            for lv in dicts_any(f, &LV_KEYS) {
                let uuid = st_any(lv, &UUID_KEYS);
                let Some(id) = cs_device(lv, uuid, cs_infos, infos) else {
                    continue;
                };
                let ci = cs_info(uuid);
                let di = infos.get(&id).and_then(Value::as_dictionary);
                let srcs = [Some(lv), ci, di];
                let encrypted = enc_type.is_some()
                    || srcs.iter().flatten().any(|d| {
                        ["Encryption", "Encrypted", "CoreStorageEncrypted"]
                            .iter()
                            .any(|k| flag(d, k) == Some(true))
                    });
                let locked = srcs.iter().flatten().any(|d| {
                    ["Locked", "CoreStorageLocked"]
                        .iter()
                        .any(|k| flag(d, k) == Some(true))
                        || st_any(
                            d,
                            &[
                                "CoreStorageLogicalVolumeStatus",
                                "CoreStorageLogicalVolumeLockState",
                                "LockStatus",
                            ],
                        )
                        .is_some_and(|s| {
                            s.to_ascii_lowercase().contains("locked")
                                && !s.to_ascii_lowercase().contains("unlocked")
                        })
                });
                let base = if stores.len() > 1 {
                    "CoreStorage-Fusion"
                } else {
                    "CoreStorage"
                };
                let state = match (encrypted, locked) {
                    (true, true) => " (encrypted, locked)",
                    (true, false) => " (encrypted, unlocked)",
                    _ => "",
                };
                out.push(Virtual {
                    model: format!("{base} {id}{state}"),
                    id,
                    stores: stores.clone(),
                    unlocked: (encrypted && !locked).then(|| "CoreStorage".to_string()),
                });
            }
        }
    }
    out
}

/// Node with device path `path` anywhere in the tree (disks, partitions, children, compounds).
fn find_node<'a>(st: &'a mut Storage, path: &str) -> Option<&'a mut SourceInfo> {
    fn walk<'b>(i: &'b mut SourceInfo, path: &str) -> Option<&'b mut SourceInfo> {
        if i.path == path {
            return Some(i);
        }
        i.children.iter_mut().find_map(|c| walk(c, path))
    }
    st.devices
        .iter_mut()
        .chain(st.groups.iter_mut())
        .find_map(|d| {
            if d.info.path == path {
                return Some(&mut d.info);
            }
            d.info
                .children
                .iter_mut()
                .chain(d.partitions.iter_mut())
                .find_map(|c| walk(c, path))
        })
}

/// Attaches a volume by the rule: on exactly one known device → `children`,
/// otherwise compound in `groups` with `members`.
fn attach(st_out: &mut Storage, mut c: SourceInfo, stores: &[String], partitions: Vec<SourceInfo>) {
    if stores.len() == 1
        && let Some(n) = find_node(st_out, &raw_path(&stores[0]))
    {
        // Partitions of a logical disk become its children.
        c.children.extend(partitions);
        n.children.push(c);
        return;
    }
    c.members = stores.iter().map(|s| raw_path(s)).collect();
    st_out.groups.push(Device {
        info: c,
        partitions,
        readable: false,
        note: None,
        system: false,
    });
}

fn has_mount(i: &SourceInfo, mounts: &[&str]) -> bool {
    i.mounts.iter().any(|m| mounts.contains(&m.as_str()))
        || i.children.iter().any(|c| has_mount(c, mounts))
}

/// Device tree from `diskutil list -plist` (`list`) and `diskutil info -plist` per identifier
/// (`infos`, missing entries are allowed). `readable` checks whether a device path is readable
/// (result and note).
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub fn build_storage(
    list: &Value,
    infos: &HashMap<String, Value>,
    readable: &dyn Fn(&str) -> (bool, Option<String>),
) -> Storage {
    build_storage_with(list, infos, &[], readable)
}

/// Like [`build_storage`], additionally with logical devices from AppleRAID/CoreStorage
/// ([`raid_sets`], [`cs_volumes`]), which are attached by the usual rule.
pub fn build_storage_with(
    list: &Value,
    infos: &HashMap<String, Value>,
    virtuals: &[Virtual],
    readable: &dyn Fn(&str) -> (bool, Option<String>),
) -> Storage {
    let mut st_out = Storage::default();
    let Some(l) = list.as_dictionary() else {
        st_out.hints.push(
            "The output of `diskutil list` is not readable – enter the device path directly."
                .into(),
        );
        return st_out;
    };
    let info_of = |id: &str| infos.get(id).and_then(Value::as_dictionary);

    // Remember containers first, build disks directly.
    let mut containers: Vec<(&Dictionary, Vec<String>)> = Vec::new();
    for e in dicts(l, "AllDisksAndPartitions") {
        let Some(id) = st(e, "DeviceIdentifier") else {
            continue;
        };
        let mut stores = physical_stores(e);
        if stores.is_empty()
            && let Some(i) = info_of(id)
        {
            stores = physical_stores(i);
        }
        if !stores.is_empty() {
            containers.push((e, stores));
            continue;
        }
        let mut info = SourceInfo {
            path: raw_path(id),
            kind: "disk".into(),
            size: num(e, "Size").unwrap_or(0),
            sector_size: 512,
            ..SourceInfo::default()
        };
        let parts: Vec<&Dictionary> = dicts(e, "Partitions").collect();
        if parts.is_empty() {
            // File system directly on the disk (USB stick without partition table).
            let v = volume_entry(e, "disk", 512);
            info.filesystem = v.filesystem;
            info.label = v.label;
            info.mounts = v.mounts;
        }
        if let Some(i) = info_of(id) {
            apply_info(&mut info, i);
        }
        let partitions = parts
            .into_iter()
            .map(|p| {
                let mut pi = volume_entry(p, "partition", info.sector_size);
                if let Some(i) = st(p, "DeviceIdentifier").and_then(info_of) {
                    apply_info(&mut pi, i);
                    // Device data belongs to the disk, not to the partition.
                    pi.model = None;
                    pi.bus = None;
                    pi.removable = false;
                }
                pi
            })
            .collect();
        st_out.devices.push(Device {
            info,
            partitions,
            readable: false,
            note: None,
            system: false,
        });
    }

    // AppleRAID/CoreStorage: detach logical disks from the list and attach them (in
    // order, so that e.g. CoreStorage on AppleRAID is found).
    for v in virtuals {
        let path = raw_path(&v.id);
        let Some(pos) = st_out.devices.iter().position(|d| d.info.path == path) else {
            continue;
        };
        let d = st_out.devices.remove(pos);
        let mut c = d.info;
        c.kind = "volume".into();
        c.model = Some(v.model.clone());
        c.bus = None;
        c.removable = false;
        c.unlocked = v.unlocked.clone();
        attach(&mut st_out, c, &v.stores, d.partitions);
    }

    for (e, stores) in containers {
        let id = st(e, "DeviceIdentifier").unwrap_or_default();
        let fusion = stores.len() > 1;
        let mut c = SourceInfo {
            path: raw_path(id),
            kind: "volume".into(),
            size: num(e, "Size").unwrap_or(0),
            sector_size: 4096,
            filesystem: Some("apfs".into()),
            model: Some(if fusion {
                format!("APFS-Fusion-Container {id}")
            } else {
                format!("APFS-Container {id}")
            }),
            ..SourceInfo::default()
        };
        if let Some(bs) = info_of(id)
            .and_then(|i| num(i, "DeviceBlockSize"))
            .filter(|b| *b > 0)
        {
            c.sector_size = bs as u32;
        }
        c.children = dicts(e, "APFSVolumes")
            .map(|v| {
                let mut vi = volume_entry(v, "volume", c.sector_size);
                vi.filesystem = Some("apfs".into());
                vi
            })
            .collect();
        attach(&mut st_out, c, &stores, Vec::new());
    }

    for d in st_out.devices.iter_mut().chain(st_out.groups.iter_mut()) {
        let (ok, note) = readable(&d.info.path);
        d.readable = ok;
        d.note = note;
        d.system = has_mount(&d.info, &SYSTEM_MOUNTS)
            || d.partitions.iter().any(|p| has_mount(p, &SYSTEM_MOUNTS));
    }
    if st_out.devices.is_empty() && st_out.groups.is_empty() {
        st_out
            .hints
            .push("`diskutil list` reports no disks – enter the device path directly.".into());
    } else if !st_out
        .devices
        .iter()
        .chain(&st_out.groups)
        .any(|d| d.readable)
    {
        st_out.hints.push(
            "Disks can only be read as root under macOS: start FLOW with `sudo` and allow the Terminal (or FLOW) Full Disk Access in System Settings under Privacy & Security → Full Disk Access."
                .into(),
        );
    }
    st_out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xml(body: &str) -> Value {
        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">{body}</plist>"#
        );
        Value::from_reader_xml(doc.as_bytes()).expect("plist")
    }

    /// `diskutil list -plist`: internal disk0 (EFI + APFS store disk0s2) with container disk3,
    /// USB disk disk2 with ExFAT, Fusion container disk5 across disk1s2 and disk4s2.
    const LIST: &str = r#"<dict>
<key>AllDisks</key><array><string>disk0</string><string>disk0s1</string><string>disk0s2</string></array>
<key>AllDisksAndPartitions</key>
<array>
  <dict>
    <key>Content</key><string>GUID_partition_scheme</string>
    <key>DeviceIdentifier</key><string>disk0</string>
    <key>OSInternal</key><false/>
    <key>Partitions</key>
    <array>
      <dict>
        <key>Content</key><string>EFI</string>
        <key>DeviceIdentifier</key><string>disk0s1</string>
        <key>DiskUUID</key><string>11111111-2222-3333-4444-555555555555</string>
        <key>Size</key><integer>314572800</integer>
        <key>VolumeName</key><string>EFI</string>
      </dict>
      <dict>
        <key>Content</key><string>Apple_APFS</string>
        <key>DeviceIdentifier</key><string>disk0s2</string>
        <key>DiskUUID</key><string>66666666-7777-8888-9999-AAAAAAAAAAAA</string>
        <key>Size</key><integer>499963174912</integer>
      </dict>
    </array>
    <key>Size</key><integer>500277790720</integer>
  </dict>
  <dict>
    <key>Content</key><string>FDisk_partition_scheme</string>
    <key>DeviceIdentifier</key><string>disk2</string>
    <key>OSInternal</key><false/>
    <key>Partitions</key>
    <array>
      <dict>
        <key>Content</key><string>Windows_NTFS</string>
        <key>DeviceIdentifier</key><string>disk2s1</string>
        <key>MountPoint</key><string>/Volumes/USB STICK</string>
        <key>Size</key><integer>32010928128</integer>
        <key>VolumeName</key><string>USB STICK</string>
      </dict>
    </array>
    <key>Size</key><integer>32015122432</integer>
  </dict>
  <dict>
    <key>APFSPhysicalStores</key>
    <array><dict><key>DeviceIdentifier</key><string>disk0s2</string></dict></array>
    <key>APFSVolumes</key>
    <array>
      <dict>
        <key>CapacityInUse</key><integer>10000000000</integer>
        <key>DeviceIdentifier</key><string>disk3s1</string>
        <key>MountedSnapshots</key>
        <array>
          <dict>
            <key>Sealed</key><string>Yes</string>
            <key>SnapshotBSD</key><string>disk3s1s1</string>
            <key>SnapshotMountPoint</key><string>/</string>
            <key>SnapshotName</key><string>com.apple.os.update-0</string>
          </dict>
        </array>
        <key>OSInternal</key><false/>
        <key>Size</key><integer>499963174912</integer>
        <key>VolumeName</key><string>Macintosh HD</string>
      </dict>
      <dict>
        <key>DeviceIdentifier</key><string>disk3s5</string>
        <key>MountPoint</key><string>/System/Volumes/Data</string>
        <key>OSInternal</key><false/>
        <key>Size</key><integer>499963174912</integer>
        <key>VolumeName</key><string>Macintosh HD - Data</string>
      </dict>
      <dict>
        <key>DeviceIdentifier</key><string>disk3s2</string>
        <key>MountPoint</key><string>/System/Volumes/Preboot</string>
        <key>OSInternal</key><false/>
        <key>Size</key><integer>499963174912</integer>
        <key>VolumeName</key><string>Preboot</string>
      </dict>
      <dict>
        <key>DeviceIdentifier</key><string>disk3s6</string>
        <key>MountPoint</key><string>/System/Volumes/VM</string>
        <key>OSInternal</key><false/>
        <key>Size</key><integer>499963174912</integer>
        <key>VolumeName</key><string>VM</string>
      </dict>
    </array>
    <key>Content</key><string>EF57347C-0000-11AA-AA11-00306543ECAC</string>
    <key>DeviceIdentifier</key><string>disk3</string>
    <key>OSInternal</key><false/>
    <key>Partitions</key><array/>
    <key>Size</key><integer>499963174912</integer>
  </dict>
  <dict>
    <key>Content</key><string>GUID_partition_scheme</string>
    <key>DeviceIdentifier</key><string>disk1</string>
    <key>Partitions</key>
    <array>
      <dict><key>Content</key><string>EFI</string><key>DeviceIdentifier</key><string>disk1s1</string><key>Size</key><integer>209715200</integer></dict>
      <dict><key>Content</key><string>Apple_APFS</string><key>DeviceIdentifier</key><string>disk1s2</string><key>Size</key><integer>120000000000</integer></dict>
    </array>
    <key>Size</key><integer>121332826112</integer>
  </dict>
  <dict>
    <key>Content</key><string>GUID_partition_scheme</string>
    <key>DeviceIdentifier</key><string>disk4</string>
    <key>Partitions</key>
    <array>
      <dict><key>Content</key><string>EFI</string><key>DeviceIdentifier</key><string>disk4s1</string><key>Size</key><integer>209715200</integer></dict>
      <dict><key>Content</key><string>Apple_APFS</string><key>DeviceIdentifier</key><string>disk4s2</string><key>Size</key><integer>999000000000</integer></dict>
    </array>
    <key>Size</key><integer>1000204886016</integer>
  </dict>
  <dict>
    <key>APFSPhysicalStores</key>
    <array>
      <dict><key>DeviceIdentifier</key><string>disk1s2</string></dict>
      <dict><key>DeviceIdentifier</key><string>disk4s2</string></dict>
    </array>
    <key>APFSVolumes</key>
    <array>
      <dict>
        <key>DeviceIdentifier</key><string>disk5s1</string>
        <key>MountPoint</key><string>/Volumes/Fusion</string>
        <key>Size</key><integer>1119000000000</integer>
        <key>VolumeName</key><string>Fusion</string>
      </dict>
    </array>
    <key>Content</key><string>EF57347C-0000-11AA-AA11-00306543ECAC</string>
    <key>DeviceIdentifier</key><string>disk5</string>
    <key>Partitions</key><array/>
    <key>Size</key><integer>1119000000000</integer>
  </dict>
</array>
<key>WholeDisks</key><array><string>disk0</string><string>disk1</string><string>disk2</string><string>disk3</string><string>disk4</string><string>disk5</string></array>
</dict>"#;

    fn info_disk0() -> Value {
        xml(r#"<dict>
<key>BusProtocol</key><string>PCI-Express</string>
<key>DeviceBlockSize</key><integer>4096</integer>
<key>DeviceIdentifier</key><string>disk0</string>
<key>DeviceNode</key><string>/dev/disk0</string>
<key>Ejectable</key><false/>
<key>IORegistryEntryName</key><string>APPLE SSD AP0512Q Media</string>
<key>Internal</key><true/>
<key>MediaName</key><string>APPLE SSD AP0512Q</string>
<key>Removable</key><false/>
<key>RemovableMedia</key><false/>
<key>TotalSize</key><integer>500277790720</integer>
<key>VirtualOrPhysical</key><string>Physical</string>
<key>WholeDisk</key><true/>
<key>WritableMedia</key><true/>
</dict>"#)
    }

    fn info_disk2() -> Value {
        xml(r#"<dict>
<key>BusProtocol</key><string>USB</string>
<key>DeviceBlockSize</key><integer>512</integer>
<key>DeviceIdentifier</key><string>disk2</string>
<key>Ejectable</key><true/>
<key>Internal</key><false/>
<key>MediaName</key><string>SanDisk Ultra</string>
<key>Removable</key><true/>
<key>RemovableMedia</key><true/>
<key>VirtualOrPhysical</key><string>Physical</string>
<key>WholeDisk</key><true/>
<key>WritableMedia</key><false/>
</dict>"#)
    }

    fn info_disk2s1() -> Value {
        xml(r#"<dict>
<key>BusProtocol</key><string>USB</string>
<key>DeviceIdentifier</key><string>disk2s1</string>
<key>FilesystemType</key><string>exfat</string>
<key>MediaName</key><string></string>
<key>MountPoint</key><string>/Volumes/USB STICK</string>
<key>ParentWholeDisk</key><string>disk2</string>
<key>VolumeName</key><string>USB STICK</string>
<key>WholeDisk</key><false/>
</dict>"#)
    }

    fn storage() -> Storage {
        let list = xml(LIST);
        let mut infos = HashMap::new();
        infos.insert("disk0".to_string(), info_disk0());
        infos.insert("disk2".to_string(), info_disk2());
        infos.insert("disk2s1".to_string(), info_disk2s1());
        let readable = |p: &str| {
            if p == "/dev/rdisk2" {
                (true, None)
            } else {
                (false, Some(NOTE_ROOT.to_string()))
            }
        };
        build_storage(&list, &infos, &readable)
    }

    #[test]
    fn ids_and_whole_disks() {
        assert_eq!(disk_id("/dev/rdisk3s1").as_deref(), Some("disk3s1"));
        assert_eq!(disk_id("disk0"), Some("disk0".into()));
        assert_eq!(disk_id("/dev/sda"), None);
        assert_eq!(whole_disk_of("/dev/disk3s1s1").as_deref(), Some("disk3"));
        assert_eq!(whole_disk_of("rdisk12s2").as_deref(), Some("disk12"));
        assert_eq!(whole_disk_of("diskX"), None);
        assert_eq!(raw_path("disk0s2"), "/dev/rdisk0s2");
    }

    #[test]
    fn info_ids_cover_disks_and_partitions() {
        let ids = info_ids(&xml(LIST));
        for id in [
            "disk0", "disk0s1", "disk0s2", "disk2", "disk2s1", "disk3", "disk5",
        ] {
            assert!(ids.iter().any(|i| i == id), "{id} missing");
        }
        assert!(
            !ids.iter().any(|i| i == "disk3s1"),
            "APFS volumes need no info"
        );
    }

    #[test]
    fn stores_from_list_and_info() {
        let d = xml(r#"<dict><key>APFSPhysicalStores</key><array>
            <dict><key>APFSPhysicalStore</key><string>disk0s2</string></dict></array></dict>"#);
        let d = d.as_dictionary().expect("dict");
        assert_eq!(physical_stores(d), vec!["disk0s2".to_string()]);
    }

    #[test]
    fn internal_disk_with_apfs_container() {
        let s = storage();
        let paths: Vec<&str> = s.devices.iter().map(|d| d.info.path.as_str()).collect();
        assert_eq!(
            paths,
            ["/dev/rdisk0", "/dev/rdisk2", "/dev/rdisk1", "/dev/rdisk4"]
        );
        let d0 = &s.devices[0];
        assert_eq!(d0.info.kind, "disk");
        assert_eq!(d0.info.model.as_deref(), Some("APPLE SSD AP0512Q"));
        assert_eq!(d0.info.bus.as_deref(), Some("PCI-Express"));
        assert_eq!(d0.info.sector_size, 4096);
        assert_eq!(d0.info.read_only, Some(false));
        assert!(!d0.info.removable);
        assert!(d0.system);
        assert!(!d0.readable);
        assert_eq!(d0.note.as_deref(), Some(NOTE_ROOT));
        assert_eq!(d0.partitions.len(), 2);
        let efi = &d0.partitions[0];
        assert_eq!(efi.path, "/dev/rdisk0s1");
        assert_eq!(efi.kind, "partition");
        assert_eq!(efi.filesystem.as_deref(), Some("vfat"));
        assert_eq!(efi.label.as_deref(), Some("EFI"));
        assert_eq!(efi.sector_size, 4096);
        let store = &d0.partitions[1];
        assert_eq!(store.filesystem.as_deref(), Some("apfs"));
        assert_eq!(store.children.len(), 1);
        let c = &store.children[0];
        assert_eq!(c.path, "/dev/rdisk3");
        assert_eq!(c.kind, "volume");
        assert_eq!(c.model.as_deref(), Some("APFS-Container disk3"));
        assert!(c.members.is_empty());
        let vols: Vec<(&str, Option<&str>, &[String])> = c
            .children
            .iter()
            .map(|v| (v.path.as_str(), v.label.as_deref(), v.mounts.as_slice()))
            .collect();
        assert_eq!(vols.len(), 4);
        assert_eq!(vols[0].0, "/dev/rdisk3s1");
        assert_eq!(vols[0].1, Some("Macintosh HD"));
        assert_eq!(vols[0].2, ["/".to_string()]);
        assert_eq!(vols[1].1, Some("Macintosh HD - Data"));
        assert_eq!(vols[1].2, ["/System/Volumes/Data".to_string()]);
        assert_eq!(vols[2].1, Some("Preboot"));
        assert_eq!(vols[3].1, Some("VM"));
        assert!(
            c.children
                .iter()
                .all(|v| v.kind == "volume" && v.filesystem.as_deref() == Some("apfs"))
        );
    }

    #[test]
    fn usb_stick_with_exfat() {
        let s = storage();
        let d = &s.devices[1];
        assert_eq!(d.info.path, "/dev/rdisk2");
        assert_eq!(d.info.bus.as_deref(), Some("USB"));
        assert_eq!(d.info.model.as_deref(), Some("SanDisk Ultra"));
        assert!(d.info.removable);
        assert_eq!(d.info.read_only, Some(true));
        assert_eq!(d.info.size, 32015122432);
        assert!(d.readable);
        assert!(d.note.is_none());
        assert!(!d.system);
        let p = &d.partitions[0];
        assert_eq!(p.path, "/dev/rdisk2s1");
        assert_eq!(p.filesystem.as_deref(), Some("exfat"));
        assert_eq!(p.label.as_deref(), Some("USB STICK"));
        assert_eq!(p.mounts, ["/Volumes/USB STICK".to_string()]);
        assert!(p.model.is_none() && p.bus.is_none());
    }

    #[test]
    fn fusion_container_is_a_group() {
        let s = storage();
        assert_eq!(s.groups.len(), 1);
        let g = &s.groups[0];
        assert_eq!(g.info.path, "/dev/rdisk5");
        assert_eq!(g.info.model.as_deref(), Some("APFS-Fusion-Container disk5"));
        assert_eq!(
            g.info.members,
            ["/dev/rdisk1s2".to_string(), "/dev/rdisk4s2".to_string()]
        );
        assert_eq!(g.info.children.len(), 1);
        assert_eq!(g.info.children[0].label.as_deref(), Some("Fusion"));
        assert!(!g.system);
        // The stores remain ordinary partitions of their disks, without a container below.
        for d in &s.devices[2..] {
            assert!(d.partitions.iter().all(|p| p.children.is_empty()));
        }
        // At least one device readable: no root note.
        assert!(s.hints.is_empty());
    }

    #[test]
    fn hint_when_nothing_readable() {
        let s = build_storage(&xml(LIST), &HashMap::new(), &|_| {
            (false, Some(NOTE_ROOT.into()))
        });
        assert_eq!(s.hints.len(), 1);
        assert!(s.hints[0].contains("sudo"));
        let empty = build_storage(&xml("<dict/>"), &HashMap::new(), &|_| (true, None));
        assert!(empty.devices.is_empty());
        assert_eq!(empty.hints.len(), 1);
    }

    fn disk(id: &str, parts: &[(&str, &str)]) -> String {
        let p: String = parts
            .iter()
            .map(|(pid, c)| {
                format!(
                    "<dict><key>Content</key><string>{c}</string><key>DeviceIdentifier</key><string>{pid}</string><key>Size</key><integer>1000</integer></dict>"
                )
            })
            .collect();
        format!(
            "<dict><key>Content</key><string>GUID_partition_scheme</string><key>DeviceIdentifier</key><string>{id}</string><key>Partitions</key><array>{p}</array><key>Size</key><integer>2000</integer></dict>"
        )
    }

    fn list_of(disks: &[String]) -> Value {
        xml(&format!(
            "<dict><key>AllDisksAndPartitions</key><array>{}</array></dict>",
            disks.concat()
        ))
    }

    /// Logical disk with a file system directly on it.
    fn plain(id: &str, name: &str) -> String {
        format!(
            "<dict><key>Content</key><string>Apple_HFS</string><key>DeviceIdentifier</key><string>{id}</string><key>MountPoint</key><string>/Volumes/{name}</string><key>Size</key><integer>900</integer><key>VolumeName</key><string>{name}</string></dict>"
        )
    }

    fn ok(_: &str) -> (bool, Option<String>) {
        (true, None)
    }

    #[test]
    fn appleraid_mirror_is_a_group() {
        let list = list_of(&[
            disk("disk2", &[("disk2s1", "EFI"), ("disk2s2", "Apple_RAID")]),
            disk("disk3", &[("disk3s1", "EFI"), ("disk3s2", "Apple_RAID")]),
            plain("disk4", "Spiegel"),
        ]);
        let raid = xml(r#"<dict><key>AppleRAIDSets</key><array><dict>
<key>AppleRAIDSetUUID</key><string>11111111-2222-3333-4444-555555555555</string>
<key>BSD Name</key><string>disk4</string>
<key>Level</key><string>Mirror</string>
<key>Name</key><string>Spiegel</string>
<key>Status</key><string>Online</string>
<key>Members</key><array>
 <dict><key>AppleRAIDMemberUUID</key><string>A</string><key>BSD Name</key><string>disk2s2</string><key>Status</key><string>Online</string></dict>
 <dict><key>AppleRAIDMemberUUID</key><string>B</string><key>BSD Name</key><string>disk3s2</string><key>Status</key><string>Online</string></dict>
</array></dict></array></dict>"#);
        let infos = HashMap::new();
        let v = raid_sets(Some(&raid), &infos);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].stores, ["disk2s2", "disk3s2"]);
        let s = build_storage_with(&list, &infos, &v, &ok);
        assert_eq!(s.devices.len(), 2);
        assert_eq!(s.groups.len(), 1);
        let g = &s.groups[0].info;
        assert_eq!(g.path, "/dev/rdisk4");
        assert_eq!(g.kind, "volume");
        assert_eq!(g.model.as_deref(), Some("AppleRAID disk4 (Mirror)"));
        assert_eq!(g.members, ["/dev/rdisk2s2", "/dev/rdisk3s2"]);
        assert_eq!(g.label.as_deref(), Some("Spiegel"));
    }

    #[test]
    fn appleraid_from_info_fallback() {
        let info = |body: &str| xml(&format!("<dict>{body}</dict>"));
        let mut infos = HashMap::new();
        infos.insert(
            "disk4".to_string(),
            info("<key>DeviceIdentifier</key><string>disk4</string><key>RAIDMaster</key><true/><key>RAIDSetLevelType</key><string>Mirror</string><key>RAIDSetMembers</key><array><string>A</string><string>B</string></array>"),
        );
        for (id, u) in [("disk2s2", "A"), ("disk3s2", "B")] {
            infos.insert(
                id.to_string(),
                info(&format!("<key>DeviceIdentifier</key><string>{id}</string><key>RAIDSlice</key><true/><key>RAIDMemberUUID</key><string>{u}</string>")),
            );
        }
        let v = raid_sets(None, &infos);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].id, "disk4");
        assert_eq!(v[0].stores, ["disk2s2", "disk3s2"]);
        assert_eq!(v[0].model, "AppleRAID disk4 (Mirror)");
    }

    #[test]
    fn corestorage_lv_on_one_pv_is_child() {
        let list = list_of(&[
            disk(
                "disk0",
                &[("disk0s1", "EFI"), ("disk0s2", "Apple_CoreStorage")],
            ),
            plain("disk1", "Macintosh HD"),
        ]);
        let cs = xml(
            r#"<dict><key>CoreStorageLogicalVolumeGroups</key><array><dict>
<key>CoreStorageUUID</key><string>LVG-1</string>
<key>CoreStoragePhysicalVolumes</key><array><dict><key>CoreStorageUUID</key><string>PV-1</string></dict></array>
<key>CoreStorageLogicalVolumeFamilies</key><array><dict>
 <key>CoreStorageUUID</key><string>LVF-1</string>
 <key>CoreStorageLogicalVolumeFamilyEncryptionType</key><string>AES-XTS</string>
 <key>CoreStorageLogicalVolumes</key><array><dict><key>CoreStorageUUID</key><string>LV-1</string></dict></array>
</dict></array></dict></array></dict>"#,
        );
        assert_eq!(cs_uuids(&cs), ["PV-1", "LV-1"]);
        let mut cs_infos = HashMap::new();
        cs_infos.insert(
            "PV-1".to_string(),
            xml("<dict><key>DeviceIdentifier</key><string>disk0s2</string></dict>"),
        );
        cs_infos.insert(
            "LV-1".to_string(),
            xml("<dict><key>DeviceIdentifier</key><string>disk1</string><key>CoreStorageLogicalVolumeStatus</key><string>Online</string></dict>"),
        );
        let v = cs_volumes(&cs, &cs_infos, &HashMap::new());
        assert_eq!(v.len(), 1);
        let s = build_storage_with(&list, &HashMap::new(), &v, &ok);
        assert!(s.groups.is_empty());
        assert_eq!(s.devices.len(), 1);
        let p = &s.devices[0].partitions[1];
        assert_eq!(p.filesystem.as_deref(), Some("corestorage"));
        let lv = &p.children[0];
        assert_eq!(lv.path, "/dev/rdisk1");
        assert_eq!(
            lv.model.as_deref(),
            Some("CoreStorage disk1 (encrypted, unlocked)")
        );
        assert_eq!(lv.unlocked.as_deref(), Some("CoreStorage"));
        assert_eq!(lv.mounts, ["/Volumes/Macintosh HD"]);
    }

    #[test]
    fn corestorage_fusion_is_a_group() {
        let list = list_of(&[
            disk(
                "disk0",
                &[("disk0s1", "EFI"), ("disk0s2", "Apple_CoreStorage")],
            ),
            disk(
                "disk1",
                &[("disk1s1", "EFI"), ("disk1s2", "Apple_CoreStorage")],
            ),
            plain("disk2", "Fusion HD"),
        ]);
        // PVs without `cs info`, assignment via `diskutil info` (CoreStorage UUID of the partitions).
        let cs = xml(
            r#"<dict><key>CoreStorageLogicalVolumeGroups</key><array><dict>
<key>CoreStoragePhysicalVolumes</key><array><string>PV-A</string><string>PV-B</string></array>
<key>CoreStorageLogicalVolumeFamilies</key><array><dict>
 <key>CoreStorageLogicalVolumes</key><array><dict><key>CoreStorageUUID</key><string>LV-F</string><key>DeviceIdentifier</key><string>disk2</string></dict></array>
</dict></array></dict></array></dict>"#,
        );
        let mut infos = HashMap::new();
        for (id, u) in [("disk0s2", "PV-A"), ("disk1s2", "PV-B")] {
            infos.insert(
                id.to_string(),
                xml(&format!("<dict><key>DeviceIdentifier</key><string>{id}</string><key>CoreStoragePVUUID</key><string>{u}</string></dict>")),
            );
        }
        let v = cs_volumes(&cs, &HashMap::new(), &infos);
        let s = build_storage_with(&list, &infos, &v, &ok);
        assert_eq!(s.devices.len(), 2);
        assert_eq!(s.groups.len(), 1);
        let g = &s.groups[0].info;
        assert_eq!(g.model.as_deref(), Some("CoreStorage-Fusion disk2"));
        assert_eq!(g.members, ["/dev/rdisk0s2", "/dev/rdisk1s2"]);
        assert!(g.unlocked.is_none());
    }
}
