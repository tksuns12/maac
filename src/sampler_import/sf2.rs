//! Pure-Rust SoundFont 2 (`.sf2`, RIFF `sfbk`) parser.

use std::collections::BTreeMap;
use std::path::Path;

use super::{sanitize_maac_ident, ImportedInstrument, ImportedSample, ImportedZone};

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct Sf2PresetInfo {
    pub bank: u16,
    pub program: u16,
    pub name: String,
}

#[derive(Clone, Debug)]
struct Phdr {
    name: String,
    preset: u16,
    bank: u16,
    bag_ndx: u16,
}

#[derive(Clone, Debug)]
struct Inst {
    bag_ndx: u16,
}

#[derive(Clone, Copy, Debug)]
struct Bag {
    gen_ndx: u16,
}

#[derive(Clone, Copy, Debug)]
struct Gen {
    oper: u16,
    amount: u16,
}

#[derive(Clone, Debug)]
struct Shdr {
    name: String,
    start: u32,
    end: u32,
    start_loop: u32,
    end_loop: u32,
    sample_rate: u32,
    original_pitch: u8,
    sample_link: u16,
    sample_type: u16,
}

struct ParsedSf2 {
    smpl: Vec<i16>,
    phdrs: Vec<Phdr>,
    pbags: Vec<Bag>,
    pgens: Vec<Gen>,
    insts: Vec<Inst>,
    ibags: Vec<Bag>,
    igens: Vec<Gen>,
    shdrs: Vec<Shdr>,
}

fn read_u16(bytes: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([bytes[off], bytes[off + 1]])
}

fn read_u32(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

fn read_ascii_20(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_owned()
}

fn parse_sf2_bytes(data: &[u8]) -> Result<ParsedSf2, String> {
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"sfbk" {
        return Err("not a valid RIFF SoundFont 2 (.sf2) file".into());
    }
    let mut smpl: Vec<i16> = Vec::new();
    let mut phdrs = Vec::new();
    let mut pbags = Vec::new();
    let mut pgens = Vec::new();
    let mut insts = Vec::new();
    let mut ibags = Vec::new();
    let mut igens = Vec::new();
    let mut shdrs = Vec::new();

    let mut pos = 12usize;
    while data.len().saturating_sub(pos) >= 8 {
        let id = &data[pos..pos + 4];
        let size = read_u32(data, pos + 4) as usize;
        let body_start = pos + 8;
        let body_end = body_start.saturating_add(size).min(data.len());
        if id == b"LIST" && body_end >= body_start + 4 {
            let list_type = &data[body_start..body_start + 4];
            let mut sub = body_start + 4;
            while body_end.saturating_sub(sub) >= 8 {
                let sid = &data[sub..sub + 4];
                let ssize = read_u32(data, sub + 4) as usize;
                let sstart = sub + 8;
                let send = sstart.saturating_add(ssize).min(body_end);
                let chunk = &data[sstart..send];
                match (list_type, sid) {
                    (b"sdta", b"smpl") => {
                        smpl.reserve(chunk.len() / 2);
                        for pair in chunk.as_chunks::<2>().0 {
                            smpl.push(i16::from_le_bytes([pair[0], pair[1]]));
                        }
                    }
                    (b"pdta", b"phdr") => {
                        for rec in chunk.as_chunks::<38>().0 {
                            phdrs.push(Phdr {
                                name: read_ascii_20(&rec[0..20]),
                                preset: read_u16(rec, 20),
                                bank: read_u16(rec, 22),
                                bag_ndx: read_u16(rec, 24),
                            });
                        }
                    }
                    (b"pdta", b"pbag") => {
                        for rec in chunk.as_chunks::<4>().0 {
                            pbags.push(Bag {
                                gen_ndx: read_u16(rec, 0),
                            });
                        }
                    }
                    (b"pdta", b"pgen") => {
                        for rec in chunk.as_chunks::<4>().0 {
                            pgens.push(Gen {
                                oper: read_u16(rec, 0),
                                amount: read_u16(rec, 2),
                            });
                        }
                    }
                    (b"pdta", b"inst") => {
                        for rec in chunk.as_chunks::<22>().0 {
                            insts.push(Inst {
                                bag_ndx: read_u16(rec, 20),
                            });
                        }
                    }
                    (b"pdta", b"ibag") => {
                        for rec in chunk.as_chunks::<4>().0 {
                            ibags.push(Bag {
                                gen_ndx: read_u16(rec, 0),
                            });
                        }
                    }
                    (b"pdta", b"igen") => {
                        for rec in chunk.as_chunks::<4>().0 {
                            igens.push(Gen {
                                oper: read_u16(rec, 0),
                                amount: read_u16(rec, 2),
                            });
                        }
                    }
                    (b"pdta", b"shdr") => {
                        for rec in chunk.as_chunks::<46>().0 {
                            shdrs.push(Shdr {
                                name: read_ascii_20(&rec[0..20]),
                                start: read_u32(rec, 20),
                                end: read_u32(rec, 24),
                                start_loop: read_u32(rec, 28),
                                end_loop: read_u32(rec, 32),
                                sample_rate: read_u32(rec, 36),
                                original_pitch: rec[40],
                                sample_link: read_u16(rec, 42),
                                sample_type: read_u16(rec, 44),
                            });
                        }
                    }
                    _ => {}
                }
                sub = send.saturating_add(ssize & 1);
            }
        }
        pos = body_end.saturating_add(size & 1);
    }

    if phdrs.len() < 2 || insts.len() < 2 || shdrs.len() < 2 || smpl.is_empty() {
        return Err(
            "SoundFont 2 file is missing required preset, instrument, or sample data".into(),
        );
    }
    Ok(ParsedSf2 {
        smpl,
        phdrs,
        pbags,
        pgens,
        insts,
        ibags,
        igens,
        shdrs,
    })
}

fn timecents_to_seconds(tc: i16) -> f32 {
    2.0_f32.powf(f32::from(tc) / 1200.0).clamp(0.001, 20.0)
}

/// List all `(bank, program, name)` presets stored in an in-memory `.sf2` byte slice.
pub fn list_sf2_presets_bytes(bytes: &[u8]) -> Result<Vec<Sf2PresetInfo>, String> {
    let sf2 = parse_sf2_bytes(bytes)?;
    let mut presets: Vec<Sf2PresetInfo> = sf2
        .phdrs
        .iter()
        .take(sf2.phdrs.len().saturating_sub(1))
        .map(|p| Sf2PresetInfo {
            bank: p.bank,
            program: p.preset,
            name: if p.name.is_empty() {
                format!("Bank {} Prog {}", p.bank, p.preset)
            } else {
                p.name.clone()
            },
        })
        .collect();
    presets.sort_by_key(|p| (p.bank, p.program));
    Ok(presets)
}

/// List all `(bank, program, name)` presets stored in a `.sf2` file.
pub fn list_sf2_presets(path: &Path) -> Result<Vec<Sf2PresetInfo>, String> {
    let bytes =
        std::fs::read(path).map_err(|err| format!("failed to read {}: {err}", path.display()))?;
    list_sf2_presets_bytes(&bytes)
}

/// Parse one `(bank, program)` preset from a `.sf2` file into our unified
/// `ImportedInstrument` representation.
pub fn parse_sf2_preset(
    path: &Path,
    bank: u16,
    program: u16,
) -> Result<ImportedInstrument, String> {
    let bytes =
        std::fs::read(path).map_err(|err| format!("failed to read {}: {err}", path.display()))?;
    let fallback = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "sf2_instrument".into());
    parse_sf2_preset_bytes(&bytes, bank, program, &fallback)
}

#[derive(Clone, Copy, Debug, Default)]
struct InstZoneDefaults {
    key_range: Option<(u8, u8)>,
    vel_range: Option<(u8, u8)>,
    root_override: Option<Option<u8>>,
    sample_modes: Option<u16>,
    attack_s: Option<f32>,
    decay_s: Option<f32>,
    sustain: Option<f32>,
    release_s: Option<f32>,
}

fn bag_range(
    bags: &[Bag],
    start_ndx: u16,
    end_ndx: u16,
    kind: &str,
) -> Result<std::ops::Range<usize>, String> {
    let start = usize::from(start_ndx);
    let end = usize::from(end_ndx);
    // Each iteration reads bags[idx] and bags[idx + 1].
    let max_end = bags.len().saturating_sub(1);
    if start > end || end > max_end {
        return Err(format!(
            "SF2 contains invalid {kind} bag range {start}..{end} (available {max_end})"
        ));
    }
    Ok(start..end)
}

fn gen_slice<'a>(
    gens: &'a [Gen],
    start_ndx: u16,
    end_ndx: u16,
    kind: &str,
) -> Result<&'a [Gen], String> {
    let start = usize::from(start_ndx);
    let end = usize::from(end_ndx);
    if start > end || end > gens.len() {
        return Err(format!(
            "SF2 contains invalid {kind} generator range {start}..{end} (table length {})",
            gens.len()
        ));
    }
    Ok(&gens[start..end])
}

/// Parse one `(bank, program)` preset from in-memory `.sf2` bytes into our
/// unified `ImportedInstrument` representation (usable in WebAssembly).
pub fn parse_sf2_preset_bytes(
    bytes: &[u8],
    bank: u16,
    program: u16,
    fallback_name: &str,
) -> Result<ImportedInstrument, String> {
    let sf2 = parse_sf2_bytes(bytes)?;

    let preset_idx = sf2
        .phdrs
        .iter()
        .take(sf2.phdrs.len().saturating_sub(1))
        .position(|p| p.bank == bank && p.preset == program)
        .ok_or_else(|| format!("preset bank={bank} program={program} not found in SF2"))?;

    let phdr = &sf2.phdrs[preset_idx];
    let next_phdr = &sf2.phdrs[preset_idx + 1];
    let pbag_range = bag_range(&sf2.pbags, phdr.bag_ndx, next_phdr.bag_ndx, "preset")?;

    let mut samples_out: Vec<ImportedSample> = Vec::new();
    let mut sample_map: BTreeMap<(usize, Option<usize>, u8, bool), usize> = BTreeMap::new();
    let mut zones_out: Vec<ImportedZone> = Vec::new();
    let mut attack_s = 0.005_f32;
    let mut decay_s = 0.25_f32;
    let mut sustain = 0.85_f32;
    let mut release_s = 0.25_f32;
    let mut has_stereo = false;

    let mut preset_global_key_range: Option<(u8, u8)> = None;
    let mut preset_global_vel_range: Option<(u8, u8)> = None;

    for (p_offset, pbag_idx) in pbag_range.enumerate() {
        let pgens = gen_slice(
            &sf2.pgens,
            sf2.pbags[pbag_idx].gen_ndx,
            sf2.pbags[pbag_idx + 1].gen_ndx,
            "preset",
        )?;
        let mut local_p_key_range: Option<(u8, u8)> = None;
        let mut local_p_vel_range: Option<(u8, u8)> = None;
        let mut inst_id: Option<usize> = None;
        for g in pgens {
            match g.oper {
                43 => {
                    let lo = (g.amount & 0xFF) as u8;
                    let hi = ((g.amount >> 8) as u8).min(127);
                    local_p_key_range = Some((lo, hi));
                }
                44 => {
                    let lo = (g.amount & 0xFF) as u8;
                    let hi = ((g.amount >> 8) as u8).min(127);
                    local_p_vel_range = Some((lo, hi));
                }
                41 => inst_id = Some(usize::from(g.amount)),
                _ => {}
            }
        }
        let Some(inst_idx) = inst_id else {
            // SF2 §7.3: first preset zone with no `instrument` generator is the
            // preset global zone supplying default keyRange/velRange.
            if p_offset == 0 {
                preset_global_key_range = local_p_key_range;
                preset_global_vel_range = local_p_vel_range;
            }
            continue;
        };
        if inst_idx + 1 >= sf2.insts.len() {
            continue;
        }
        let (p_key_lo, p_key_hi) = local_p_key_range
            .or(preset_global_key_range)
            .unwrap_or((0, 127));
        let (p_vel_lo, p_vel_hi) = local_p_vel_range
            .or(preset_global_vel_range)
            .unwrap_or((0, 127));

        let ibag_range = bag_range(
            &sf2.ibags,
            sf2.insts[inst_idx].bag_ndx,
            sf2.insts[inst_idx + 1].bag_ndx,
            "instrument",
        )?;

        let mut inst_global = InstZoneDefaults::default();

        for (offset, ibag_idx) in ibag_range.enumerate() {
            let igens = gen_slice(
                &sf2.igens,
                sf2.ibags[ibag_idx].gen_ndx,
                sf2.ibags[ibag_idx + 1].gen_ndx,
                "instrument",
            )?;
            let mut local_key_range: Option<(u8, u8)> = None;
            let mut local_vel_range: Option<(u8, u8)> = None;
            let mut local_root_override: Option<Option<u8>> = None;
            let mut local_sample_modes: Option<u16> = None;
            let mut local_attack: Option<f32> = None;
            let mut local_decay: Option<f32> = None;
            let mut local_sustain: Option<f32> = None;
            let mut local_release: Option<f32> = None;
            let mut shdr_id: Option<usize> = None;

            for g in igens {
                match g.oper {
                    34 => {
                        local_attack = Some(timecents_to_seconds(g.amount as i16));
                    }
                    36 => {
                        local_decay = Some(timecents_to_seconds(g.amount as i16));
                    }
                    37 => {
                        let cb = (g.amount as i16).clamp(0, 1000) as f32;
                        local_sustain = Some(10.0_f32.powf(-cb / 200.0).clamp(0.0, 1.0));
                    }
                    38 => {
                        local_release = Some(timecents_to_seconds(g.amount as i16));
                    }
                    43 => {
                        let lo = (g.amount & 0xFF) as u8;
                        let hi = ((g.amount >> 8) as u8).min(127);
                        local_key_range = Some((lo, hi));
                    }
                    44 => {
                        let lo = (g.amount & 0xFF) as u8;
                        let hi = ((g.amount >> 8) as u8).min(127);
                        local_vel_range = Some((lo, hi));
                    }
                    53 => shdr_id = Some(usize::from(g.amount)),
                    54 => local_sample_modes = Some(g.amount),
                    58 => {
                        if g.amount <= 127 {
                            local_root_override = Some(Some(g.amount as u8));
                        } else if g.amount == u16::MAX {
                            local_root_override = Some(None);
                        }
                    }
                    _ => {}
                }
            }

            let Some(s_idx) = shdr_id else {
                // SF2 §7.3 / §7.9: first instrument zone with no `sampleID` is
                // the global zone whose generators serve as defaults for later
                // zones unless overridden locally.
                if offset == 0 {
                    inst_global = InstZoneDefaults {
                        key_range: local_key_range,
                        vel_range: local_vel_range,
                        root_override: local_root_override,
                        sample_modes: local_sample_modes,
                        attack_s: local_attack,
                        decay_s: local_decay,
                        sustain: local_sustain,
                        release_s: local_release,
                    };
                }
                continue;
            };

            let (inst_key_lo, inst_key_hi) = local_key_range
                .or(inst_global.key_range)
                .unwrap_or((0, 127));
            let (inst_vel_lo, inst_vel_hi) = local_vel_range
                .or(inst_global.vel_range)
                .unwrap_or((0, 127));
            let key_lo = p_key_lo.max(inst_key_lo);
            let key_hi = p_key_hi.min(inst_key_hi);
            let vel_lo = p_vel_lo.max(inst_vel_lo);
            let vel_hi = p_vel_hi.min(inst_vel_hi);

            if s_idx + 1 >= sf2.shdrs.len() || key_lo > key_hi || vel_lo > vel_hi {
                continue;
            }
            let sh = &sf2.shdrs[s_idx];
            // Skip right-channel companion of a linked stereo pair (already merged with left).
            if (sh.sample_type & 2) != 0 {
                continue;
            }
            let start = (sh.start as usize).min(sf2.smpl.len());
            let end = (sh.end as usize).min(sf2.smpl.len());
            if end <= start {
                continue;
            }

            if let Some(a) = local_attack.or(inst_global.attack_s) {
                attack_s = a;
            }
            if let Some(d) = local_decay.or(inst_global.decay_s) {
                decay_s = d;
            }
            if let Some(s) = local_sustain.or(inst_global.sustain) {
                sustain = s;
            }
            if let Some(r) = local_release.or(inst_global.release_s) {
                release_s = r;
            }

            let right_idx =
                if (sh.sample_type & 4) != 0 && usize::from(sh.sample_link) + 1 < sf2.shdrs.len() {
                    let candidate = usize::from(sh.sample_link);
                    let rsh = &sf2.shdrs[candidate];
                    let rstart = (rsh.start as usize).min(sf2.smpl.len());
                    let rend = (rsh.end as usize).min(sf2.smpl.len());
                    // Only merge as stereo when the linked right sample actually has
                    // non-zero frames; otherwise fall back safely to mono left.
                    (rend > rstart).then_some(candidate)
                } else {
                    None
                };
            if right_idx.is_some() {
                has_stereo = true;
            }

            let root_override = local_root_override.or(inst_global.root_override).flatten();
            let root = root_override.unwrap_or(if sh.original_pitch <= 127 {
                sh.original_pitch
            } else {
                60
            });
            let sample_modes = local_sample_modes.or(inst_global.sample_modes).unwrap_or(0);
            let looped = (sample_modes & 1) != 0;
            let cache_key = (s_idx, right_idx, root, looped);
            let sample_index = if let Some(&existing) = sample_map.get(&cache_key) {
                existing
            } else {
                let frames = end - start;
                let (channels, pcm) = if let Some(r_idx) = right_idx {
                    let rsh = &sf2.shdrs[r_idx];
                    let rstart = (rsh.start as usize).min(sf2.smpl.len());
                    let rend = (rsh.end as usize).min(sf2.smpl.len());
                    let rframes = rend.saturating_sub(rstart);
                    let len = frames.min(rframes);
                    if len == 0 {
                        continue;
                    }
                    let mut interleaved = Vec::with_capacity(len * 2);
                    for i in 0..len {
                        interleaved.push(f32::from(sf2.smpl[start + i]) / 32768.0);
                        interleaved.push(f32::from(sf2.smpl[rstart + i]) / 32768.0);
                    }
                    (2u8, interleaved)
                } else {
                    let mono: Vec<f32> = sf2.smpl[start..end]
                        .iter()
                        .map(|&v| f32::from(v) / 32768.0)
                        .collect();
                    (1u8, mono)
                };
                let loop_range =
                    if looped && sh.end_loop > sh.start_loop && sh.start_loop >= sh.start {
                        let ls = sh.start_loop - sh.start;
                        let le = (sh.end_loop - sh.start)
                            .min((pcm.len() / usize::from(channels)) as u32);
                        (le > ls + 1).then_some((ls, le))
                    } else {
                        None
                    };
                let idx = samples_out.len();
                samples_out.push(ImportedSample {
                    id: format!("s{}_{}", idx + 1, sanitize_maac_ident(&sh.name)),
                    rate_hz: sh.sample_rate.max(8_000),
                    channels,
                    root_midi: root,
                    loop_range,
                    samples: pcm,
                });
                sample_map.insert(cache_key, idx);
                idx
            };
            zones_out.push(ImportedZone {
                sample_index,
                low_key: key_lo,
                high_key: key_hi,
                low_vel: vel_lo,
                high_vel: vel_hi,
            });
        }
    }

    if zones_out.is_empty() || samples_out.is_empty() {
        return Err(format!(
            "SF2 preset '{}' contained no playable zones",
            phdr.name
        ));
    }

    let name = if phdr.name.is_empty() {
        if fallback_name.trim().is_empty() {
            "sf2_instrument".into()
        } else {
            fallback_name.trim().to_owned()
        }
    } else {
        phdr.name.clone()
    };

    Ok(ImportedInstrument {
        slug: sanitize_maac_ident(&name),
        name,
        channels: if has_stereo { 2 } else { 1 },
        attack_s,
        decay_s,
        sustain,
        release_s,
        samples: samples_out,
        zones: zones_out,
        warnings: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_chunk(buf: &mut Vec<u8>, id: &[u8; 4], body: &[u8]) {
        buf.extend_from_slice(id);
        buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
        buf.extend_from_slice(body);
        if body.len() % 2 == 1 {
            buf.push(0);
        }
    }

    fn write_list(buf: &mut Vec<u8>, list_type: &[u8; 4], body: &[u8]) {
        let mut inner = Vec::with_capacity(4 + body.len());
        inner.extend_from_slice(list_type);
        inner.extend_from_slice(body);
        write_chunk(buf, b"LIST", &inner);
    }

    type TestShdr<'a> = (&'a str, u32, u32, u32, u32, u32, u8, u16, u16);

    #[allow(clippy::too_many_arguments)]
    fn assemble_sf2(
        smpl: &[i16],
        pbag_gen_ndxs: &[u16],
        pgens: &[(u16, u16)],
        ibag_gen_ndxs: &[u16],
        igens: &[(u16, u16)],
        shdrs: &[TestShdr<'_>],
        phdr_bag_end: u16,
        inst_bag_end: u16,
    ) -> Vec<u8> {
        let mut smpl_bytes = Vec::with_capacity(smpl.len() * 2);
        for &s in smpl {
            smpl_bytes.extend_from_slice(&s.to_le_bytes());
        }
        let mut sdta = Vec::new();
        write_chunk(&mut sdta, b"smpl", &smpl_bytes);

        let mut phdr = Vec::new();
        let mut p0 = [0u8; 38];
        p0[..4].copy_from_slice(b"Test");
        phdr.extend_from_slice(&p0);
        let mut eop = [0u8; 38];
        eop[..3].copy_from_slice(b"EOP");
        eop[24..26].copy_from_slice(&phdr_bag_end.to_le_bytes());
        phdr.extend_from_slice(&eop);

        let mut pbag = Vec::new();
        for &g in pbag_gen_ndxs {
            pbag.extend_from_slice(&g.to_le_bytes());
            pbag.extend_from_slice(&0u16.to_le_bytes());
        }
        let mut pgen = Vec::new();
        for &(op, amt) in pgens {
            pgen.extend_from_slice(&op.to_le_bytes());
            pgen.extend_from_slice(&amt.to_le_bytes());
        }

        let mut inst = Vec::new();
        let mut i0 = [0u8; 22];
        i0[..4].copy_from_slice(b"Inst");
        inst.extend_from_slice(&i0);
        let mut eoi = [0u8; 22];
        eoi[..3].copy_from_slice(b"EOI");
        eoi[20..22].copy_from_slice(&inst_bag_end.to_le_bytes());
        inst.extend_from_slice(&eoi);

        let mut ibag = Vec::new();
        for &g in ibag_gen_ndxs {
            ibag.extend_from_slice(&g.to_le_bytes());
            ibag.extend_from_slice(&0u16.to_le_bytes());
        }
        let mut igen = Vec::new();
        for &(op, amt) in igens {
            igen.extend_from_slice(&op.to_le_bytes());
            igen.extend_from_slice(&amt.to_le_bytes());
        }

        let mut shdr = Vec::new();
        for &(name, start, end, ls, le, rate, pitch, link, stype) in shdrs {
            let mut rec = [0u8; 46];
            let nb = name.as_bytes();
            let nlen = nb.len().min(20);
            rec[..nlen].copy_from_slice(&nb[..nlen]);
            rec[20..24].copy_from_slice(&start.to_le_bytes());
            rec[24..28].copy_from_slice(&end.to_le_bytes());
            rec[28..32].copy_from_slice(&ls.to_le_bytes());
            rec[32..36].copy_from_slice(&le.to_le_bytes());
            rec[36..40].copy_from_slice(&rate.to_le_bytes());
            rec[40] = pitch;
            rec[42..44].copy_from_slice(&link.to_le_bytes());
            rec[44..46].copy_from_slice(&stype.to_le_bytes());
            shdr.extend_from_slice(&rec);
        }
        let mut eos = [0u8; 46];
        eos[..3].copy_from_slice(b"EOS");
        shdr.extend_from_slice(&eos);

        let mut pdta = Vec::new();
        write_chunk(&mut pdta, b"phdr", &phdr);
        write_chunk(&mut pdta, b"pbag", &pbag);
        write_chunk(&mut pdta, b"pgen", &pgen);
        write_chunk(&mut pdta, b"inst", &inst);
        write_chunk(&mut pdta, b"ibag", &ibag);
        write_chunk(&mut pdta, b"igen", &igen);
        write_chunk(&mut pdta, b"shdr", &shdr);

        let mut body = Vec::new();
        body.extend_from_slice(b"sfbk");
        write_list(&mut body, b"sdta", &sdta);
        write_list(&mut body, b"pdta", &pdta);

        let mut riff = Vec::new();
        riff.extend_from_slice(b"RIFF");
        riff.extend_from_slice(&(body.len() as u32).to_le_bytes());
        riff.extend_from_slice(&body);
        riff
    }

    #[test]
    fn parse_sf2_bytes_rejects_invalid_headers() {
        assert!(parse_sf2_bytes(b"").is_err());
        assert!(parse_sf2_bytes(b"RIFF\x00\x00\x00\x00WAVE").is_err());
        assert!(parse_sf2_bytes(b"NOT_A_RIFF_FILE").is_err());
    }

    #[test]
    fn read_ascii_20_stops_at_nul_and_trims() {
        let mut raw = [b' '; 20];
        raw[..10].copy_from_slice(b" Warm Pad\0");
        raw[10..15].copy_from_slice(b"junk!");
        assert_eq!(read_ascii_20(&raw), "Warm Pad");
    }

    #[test]
    fn malformed_gen_ndx_returns_error_without_panicking() {
        let smpl = vec![1000i16; 64];
        let shdrs = [("Tone", 0, 64, 10, 50, 24_000, 60, 0, 1)];

        // Non-monotonic pbag gen_ndx (5..1)
        let bad_pgen_order = assemble_sf2(
            &smpl,
            &[5, 1],
            &[(41, 0)],
            &[0, 1],
            &[(53, 0)],
            &shdrs,
            1,
            1,
        );
        assert!(parse_sf2_preset_bytes(&bad_pgen_order, 0, 0, "fb").is_err());

        // Out-of-bounds pbag gen_ndx (100..200)
        let bad_pgen_oob = assemble_sf2(
            &smpl,
            &[100, 200],
            &[(41, 0)],
            &[0, 1],
            &[(53, 0)],
            &shdrs,
            1,
            1,
        );
        assert!(parse_sf2_preset_bytes(&bad_pgen_oob, 0, 0, "fb").is_err());

        // Non-monotonic ibag gen_ndx (4..1)
        let bad_igen_order = assemble_sf2(
            &smpl,
            &[0, 1],
            &[(41, 0)],
            &[4, 1],
            &[(53, 0)],
            &shdrs,
            1,
            1,
        );
        assert!(parse_sf2_preset_bytes(&bad_igen_order, 0, 0, "fb").is_err());

        // Out-of-bounds ibag gen_ndx (50..80)
        let bad_igen_oob = assemble_sf2(
            &smpl,
            &[0, 1],
            &[(41, 0)],
            &[50, 80],
            &[(53, 0)],
            &shdrs,
            1,
            1,
        );
        assert!(parse_sf2_preset_bytes(&bad_igen_oob, 0, 0, "fb").is_err());
    }

    #[test]
    fn sf2_global_zones_inherit_sample_modes_ranges_root_and_adsr_with_local_override() {
        let smpl = vec![1000i16; 256];
        let shdrs = [
            ("PadA", 0, 128, 16, 112, 24_000, 60, 0, 1),
            ("PadB", 128, 256, 144, 240, 24_000, 72, 0, 1),
        ];
        // Preset global zone (pbag 0, no instrument): keyRange 36..84, velRange 10..110
        // Preset zone 1 (pbag 1): instrument = 0 (inherits preset global ranges)
        let pgens = [(43, 36 | (84 << 8)), (44, 10 | (110 << 8)), (41, 0)];
        let pbag = [0, 2, 3];

        // Instrument global zone (ibag 0, no sampleID):
        //   sampleModes=1 (loop), keyRange=24..96, velRange=20..120,
        //   overridingRootKey=64, attack=0 tc (1.0s), release=1200 tc (2.0s)
        // Instrument local zone 1 (ibag 1): only sampleID=0 -> inherits ALL global defaults
        // Instrument local zone 2 (ibag 2): keyRange=60..127, sampleModes=0, overridingRootKey=75,
        //   release=-1200 tc (0.5s), sampleID=1 -> overrides global defaults
        let igens = [
            // Global zone (0..6)
            (54, 1),
            (43, 24 | (96 << 8)),
            (44, 20 | (120 << 8)),
            (58, 64),
            (34, 0u16),    // 2^0 = 1.0s
            (38, 1200u16), // 2^1 = 2.0s
            // Local zone 1 (6..7)
            (53, 0),
            // Local zone 2 (7..12)
            (43, 60 | (127 << 8)),
            (54, 0),
            (58, 75),
            (38, (-1200i16) as u16), // 2^-1 = 0.5s
            (53, 1),
        ];
        let ibag = [0, 6, 7, 12];

        let bytes = assemble_sf2(&smpl, &pbag, &pgens, &ibag, &igens, &shdrs, 2, 3);
        let inst = parse_sf2_preset_bytes(&bytes, 0, 0, "pad").expect("parse sf2");

        assert_eq!(inst.zones.len(), 2);
        assert_eq!(inst.samples.len(), 2);

        // Zone 1 inherited preset global (36..84, 10..110) ∩ inst global (24..96, 20..120)
        assert_eq!(inst.zones[0].low_key, 36);
        assert_eq!(inst.zones[0].high_key, 84);
        assert_eq!(inst.zones[0].low_vel, 20);
        assert_eq!(inst.zones[0].high_vel, 110);
        // Zone 1 inherited sampleModes=1 -> loop_range present, root=64
        assert_eq!(inst.samples[0].loop_range, Some((16, 112)));
        assert_eq!(inst.samples[0].root_midi, 64);

        // Zone 2 overrode keyRange to 60..127 -> intersected with preset global 36..84 => 60..84
        assert_eq!(inst.zones[1].low_key, 60);
        assert_eq!(inst.zones[1].high_key, 84);
        // Zone 2 overrode sampleModes=0 -> loop_range None, root=75
        assert_eq!(inst.samples[1].loop_range, None);
        assert_eq!(inst.samples[1].root_midi, 75);

        // Global attack (1.0s) inherited; local release (0.5s) overrode global release (2.0s)
        assert!(
            (inst.attack_s - 1.0).abs() < 1e-3,
            "attack={}",
            inst.attack_s
        );
        assert!(
            (inst.release_s - 0.5).abs() < 1e-3,
            "release={}",
            inst.release_s
        );
    }

    #[test]
    fn sf2_non_global_first_zone_adsr_does_not_clobber_later_zone() {
        let smpl = vec![1000i16; 256];
        let shdrs = [
            ("S0", 0, 128, 16, 112, 24_000, 60, 0, 1),
            ("S1", 128, 256, 144, 240, 24_000, 72, 0, 1),
        ];
        // Both ibag 0 and ibag 1 have sampleID (neither is a global zone).
        // Zone 0 sets release=2.0s (1200 tc); Zone 1 sets release=0.25s (-2400 tc).
        let igens = [(38, 1200u16), (53, 0), (38, (-2400i16) as u16), (53, 1)];
        let bytes = assemble_sf2(&smpl, &[0, 1], &[(41, 0)], &[0, 2, 4], &igens, &shdrs, 1, 2);
        let inst = parse_sf2_preset_bytes(&bytes, 0, 0, "inst").expect("parse sf2");
        assert!(
            (inst.release_s - 0.25).abs() < 1e-3,
            "zone 0 local ADSR must not overwrite zone 1, got {}",
            inst.release_s
        );
    }

    #[test]
    fn sf2_empty_right_stereo_sample_falls_back_to_mono_without_zero_frames() {
        let smpl = vec![12_000i16; 128];
        // Left sample (sample_type = 4) linked to right sample (index 1, sample_type = 2)
        // whose start == end (0 frames).
        let shdrs = [
            ("LeftSmp", 0, 128, 10, 100, 24_000, 60, 1, 4),
            ("RightEmpty", 64, 64, 0, 0, 24_000, 60, 0, 2),
        ];
        let bytes = assemble_sf2(
            &smpl,
            &[0, 1],
            &[(41, 0)],
            &[0, 1],
            &[(53, 0)],
            &shdrs,
            1,
            1,
        );
        let inst = parse_sf2_preset_bytes(&bytes, 0, 0, "stereo_fallback").expect("parse sf2");
        assert_eq!(inst.channels, 1);
        assert_eq!(inst.samples.len(), 1);
        assert_eq!(inst.samples[0].channels, 1);
        assert_eq!(inst.samples[0].frames(), 128);
    }
}
