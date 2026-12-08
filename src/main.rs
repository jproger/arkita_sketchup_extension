use base64::{Engine as _, engine::general_purpose::STANDARD};
use skpwright::{Container, DefinitionKind, Diagnostic, Document, Material, MeshFace, Model, Release, Revision, Side, StreamDocument, detect_container};
use std::borrow::Cow;
use std::fmt::{self, Write as _};
use std::io::{self, Read, Write};

mod export;
#[cfg(windows)]
mod process_budget;
mod zip_budget;

macro_rules! diagnostic {
    ($($arg:tt)*) => { report_diagnostic(format_args!($($arg)*)) };
}

const LIMIT: u64 = 16 * 1024 * 1024;
const IMPORT_FILE_LIMIT: u64 = 32 * 1024 * 1024;
const SIZE_LIMIT_EXIT: i32 = 4;
const VIEW_LIMIT_EXIT: i32 = 5;

fn quote(value: &str) -> String {
    let mut out = String::from("\"");
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c <= '\u{1f}' => write!(out, "\\u{:04x}", c as u32).unwrap(),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[derive(Clone, Copy)]
enum ImportFormat {
    Stream(Release),
    Zip,
}

fn report_progress(phase: &str, percent: Option<usize>) {
    // Standard output remains reserved for the converted model.
    let mut diagnostics = io::stderr().lock();
    let _ = match percent {
        Some(value) => writeln!(diagnostics, "arkita-progress-v1 {phase} {value}"),
        None => writeln!(diagnostics, "arkita-progress-v1 {phase}"),
    };
}

#[derive(Default)]
struct DiagnosticLine(String);

impl fmt::Write for DiagnosticLine {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for ch in text.chars() {
            let escaped = ch.escape_default();
            if self.0.len() + escaped.len() > 240 {
                self.0.push_str("...");
                return Err(fmt::Error);
            }
            self.0.extend(escaped);
        }
        Ok(())
    }
}

fn report_diagnostic(message: fmt::Arguments<'_>) {
    let mut line = DiagnosticLine::default();
    let _ = line.write_fmt(message);
    let _ = writeln!(io::stderr().lock(), "arkita-diagnostic-v1 {}", line.0);
}

fn face_texture_coordinates(face: &MeshFace, side: Side, material: &Material,
                            vertices: &[[f64; 3]]) -> Option<Option<Vec<[f64; 2]>>> {
    let Material::Textured { applied_size_in: Some(size), .. } = material else {
        return Some(None);
    };
    if let Some(texture) = &face.texture {
        let matrix = if side == Side::Front { &texture.front } else { &texture.back };
        if matrix[2] != 0.0 || matrix[5] != 0.0 {
            diagnostic!("Projective texture coordinates are not supported");
            return None;
        }
    }
    let mapping = face.uv_xform(side, *size)?;
    let coordinates = std::iter::once(&face.outer).chain(&face.holes).flatten()
        .map(|&vertex| {
            let uv = mapping.apply(*vertices.get(vertex as usize)?);
            uv.iter().all(|coordinate| coordinate.is_finite()).then_some(uv)
        }).collect::<Option<Vec<_>>>()?;
    Some(Some(coordinates))
}

fn read_view(model: &Model, format: ImportFormat, textured_clipboard: bool) -> Option<String> {
    let modern = matches!(format, ImportFormat::Zip);
    let has_persistent_ids = match format {
        ImportFormat::Stream(release) => release.has_pids(),
        ImportFormat::Zip => true,
    };
    let mut warnings = Vec::new();
    if !model.scenes.is_empty() {
        warnings.push("scenes");
    }
    if !model.texts.is_empty() || !model.dimensions.is_empty() || !model.radial_dimensions.is_empty() {
        warnings.push("annotations");
    }
    if !model.classifications.is_empty() || !model.features.is_empty() {
        warnings.push("metadata");
    }
    if model.units.length_unit > 4 {
        diagnostic!("Unsupported document settings: unit={}, omissions={warnings:?}", model.units.length_unit);
        return None;
    }
    if !matches!(format, ImportFormat::Stream(Release::R2020)) {
        warnings.push("presentation");
    }
    let mut materials = Vec::new();
    for material in &model.materials {
        match material {
            Material::Solid { name, rgba, opacity, .. } => {
                if !(0.0..=1.0).contains(opacity) { diagnostic!("Invalid material opacity"); return None; }
                let color = [rgba[0], rgba[1], rgba[2], 255];
                materials.push(if *opacity == 1.0 { format!("[{},{color:?}]", quote(name)) }
                    else { format!("[{},{color:?},{opacity}]", quote(name)) });
            }
            Material::Textured { name, applied_size_in: Some((width, height)), image_bytes: Some(image),
                avg_rgba, texture_avg_rgba, colorized, colorize_type, opacity, .. } if textured_clipboard => {
                let mime = if image.starts_with(b"\x89PNG\r\n\x1a\n") { "image/png" }
                    else if image.starts_with(b"\xff\xd8\xff") { "image/jpeg" }
                    else { diagnostic!("Unsupported texture image format"); return None; };
                let (width, height) = (width * 0.0254, height * 0.0254);
                if !(1e-6..=1e6).contains(&width) || !(1e-6..=1e6).contains(&height)
                    || !(0.0..=1.0).contains(opacity) || image.len() > LIMIT as usize
                {
                    diagnostic!("Invalid texture dimensions, opacity or size");
                    return None;
                }
                let rgba = avg_rgba.unwrap_or([255; 4]);
                let color = [rgba[0], rgba[1], rgba[2], 255];
                let texture = serde_json::json!({
                    "mediaType": mime,
                    "image": STANDARD.encode(image),
                    "width": width,
                    "height": height,
                    "colorization": colorized.then_some(serde_json::json!({
                        "type": colorize_type,
                        "target": avg_rgba,
                        "source": texture_avg_rgba,
                    })),
                });
                materials.push(format!("[{},{color:?},{opacity},{texture}]", quote(name)));
            }
            Material::Textured { .. } => {
                diagnostic!("{}", if textured_clipboard { "Texture image or dimensions missing" } else { "Textured material" });
                return None;
            }
        }
    }
    let material = |slot: Option<u16>| -> Option<i64> {
        match slot {
            None | Some(0) => Some(-1),
            Some(s) => model.material_links.iter().find(|(key, _)| *key == s).map(|(_, i)| *i as i64),
        }
    };
    let tag = |slot: u16| -> Option<i64> {
        if slot == 0 { return Some(-1); }
        model.layer_links.iter().find(|(key, _)| *key == slot).map(|(_, i)| *i as i64)
    };
    let tags: Vec<_> = model.layers.iter()
        .map(|item| format!("[{},{},{:?}]", quote(&item.name), item.visible, item.rgba))
        .collect();
    let definitions: Vec<_> = model.definitions.iter().map(|item| {
        let group = match item.kind {
            DefinitionKind::Component => false,
            DefinitionKind::Group => true,
            DefinitionKind::Image => return None,
        };
        Some(format!("[{},{},{}]", quote(&item.name), quote(&item.description), group))
    }).collect::<Option<_>>()?;
    let definition = |reference: usize| -> Option<usize> {
        model.definition_links.iter().find(|(key, _)| *key as usize == reference).map(|(_, index)| *index)
    };
    let guides: Vec<_> = model.guides.iter().map(|guide| {
        if guide.bounds != [-1e30, 1e30] || guide.stipple != 0xffff {
            return None;
        }
        let owner = match guide.def_index {
            Some(reference) => definition(reference)? as i64,
            None => -1,
        };
        Some(format!("[{owner},{:?},{:?},{},{},{},{},{}]", guide.point_m, guide.direction,
            guide.hidden, tag(guide.layer)?, material(guide.material)?, guide.casts_shadows, guide.receives_shadows))
    }).collect::<Option<_>>()?;
    let mut meshes = Vec::new();
    let mut parent_by_slot = std::collections::HashMap::new();
    // ZIP placements have persistent IDs but no CArchive object slots.
    let placement_key = |slot: Option<usize>, pid: u32| -> Option<usize> {
        if modern { (pid != 0).then_some(pid as usize) } else { slot }
    };
    let total = model.geometry.iter().map(|run|
        1 + run.mesh.edges.len() + run.mesh.faces.len()).sum::<usize>() + model.instances.len();
    let mut completed = 0;
    let mut previous = 0;
    let mut advance = || {
        completed += 1;
        let percent = completed * 100 / total;
        if percent > previous {
            report_progress("convert", Some(percent));
            previous = percent;
        }
    };
    let mut root_count = 0;
    for run in &model.geometry {
        let owner = match run.def_index {
            Some(reference) => definition(reference)? as i64,
            None => -1,
        };
        if owner == -1 { root_count += 1; }
        if !run.sections.is_empty() || !run.polylines.is_empty() || !run.images.is_empty()
            || run.topology.images_placed != 0
            || !run.relationships.is_empty()
        {
            diagnostic!("Unsupported entity list: sections={}, polylines={}, images={}, relations={}",
                run.sections.len(), run.polylines.len(),
                run.images.len().max(run.topology.images_placed), run.relationships.len());
            return None;
        }
        for child in &run.placed {
            if parent_by_slot.insert(placement_key(child.slot, child.pid)?, owner).is_some() { return None; }
        }
        let mut edges = Vec::new();
        let mut members = vec![0; run.curves.len()];
        for edge in &run.mesh.edges {
            if material(edge.material)? != -1 {
                if !warnings.contains(&"edgeColors") {
                    warnings.push("edgeColors");
                }
            }
            let curve_index = match edge.curve {
                Some(index) => {
                    *members.get_mut(index as usize)? += 1;
                    index as i64
                }
                None => -1,
            };
            edges.push(format!("[{},{},{},{},{},{},{},{},{}]",
                edge.v0, edge.v1, edge.hidden, edge.casts_shadows, edge.receives_shadows,
                tag(edge.layer)?, edge.soft, edge.smooth, curve_index));
            advance();
        }
        let curves: Vec<_> = run.curves.iter().zip(members).map(|(curve, actual)| {
            if actual == 0 || actual != curve.members {
                return None;
            }
            let Some(arc) = &curve.arc else { return Some("null".to_owned()); };
            let sweep = arc.end_rad - arc.start_rad;
            if !arc.radius_m.is_finite() || arc.radius_m <= 0.0 || !sweep.is_finite()
                || sweep == 0.0 || sweep.abs() > std::f64::consts::TAU + 1e-12
            {
                return None;
            }
            let x_axis = arc.x_axis_m.map(|coordinate| coordinate / arc.radius_m);
            Some(format!("[{:?},{:?},{x_axis:?},{},{},{sweep}]",
                arc.center_m, arc.normal, arc.radius_m, arc.start_rad))
        }).collect::<Option<_>>()?;
        let mut faces = Vec::new();
        for face in &run.mesh.faces {
            if !(3..=128).contains(&face.outer.len()) || face.holes.iter().any(|ring| !(3..=128).contains(&ring.len())) {
                diagnostic!("Unsupported face: outer={}, largest hole={}", face.outer.len(),
                    face.holes.iter().map(Vec::len).max().unwrap_or(0));
                return None;
            }
            let front = material(face.front_material)?;
            let back = material(face.back_material)?;
            let mut row = format!("[{:?},{front},{back},{},{},{},{},{:?}", face.outer, face.hidden,
                face.casts_shadows, face.receives_shadows, tag(face.layer)?, face.holes);
            if textured_clipboard {
                let coordinates = |index: i64, side| {
                    if index < 0 { return Some(None); }
                    face_texture_coordinates(face, side, &model.materials[index as usize], &run.mesh.vertices)
                };
                let mapping = [coordinates(front, Side::Front)?, coordinates(back, Side::Back)?];
                if mapping.iter().any(Option::is_some) {
                    write!(row, ",{}", serde_json::to_string(&mapping).ok()?).ok()?;
                }
            }
            row.push(']');
            faces.push(row);
            advance();
        }
        let points: Vec<_> = run.guide_points.iter().map(|point| {
            Some(format!("[{:?},{:?},{},{},{},{},{},{}]", point.point_m, point.anchor_m, point.flag,
                point.hidden, tag(point.layer)?, material(point.material)?, point.casts_shadows, point.receives_shadows))
        }).collect::<Option<_>>()?;
        meshes.push(format!("[{owner},{:?},[{}],[{}],[{}],[{}]]",
            run.mesh.vertices, edges.join(","), faces.join(","), curves.join(","), points.join(",")));
        advance();
    }
    if root_count != 1 { diagnostic!("Expected one root entity list, got {root_count}"); return None; }
    let mut instances = Vec::new();
    for (index, item) in model.instances.iter().enumerate() {
        let owner = parent_by_slot.remove(&placement_key(item.slot, item.pid)?).unwrap_or(-1);
        let t = item.transform;
        // Earlier streams have archive slots for hierarchy but no persistent IDs.
        let pid = if has_persistent_ids { item.pid } else { u32::try_from(index + 1).ok()? };
        if pid == 0 || t[12] != 1.0 || !t.iter().all(|v| v.is_finite()) { return None; }
        let position = if modern { [t[9], t[10], t[11]].map(|coordinate| coordinate * 0.0254) }
                       else { item.translation_m };
        let transform = [t[0], t[3], t[6], 0.0, t[1], t[4], t[7], 0.0, t[2], t[5], t[8],
            0.0, position[0], position[1], position[2], 1.0];
        instances.push(format!("[{owner},{},{},{},{},{transform:?},{},{},{},{},{},{}]",
            definition(item.defref as usize)?, pid, quote(item.name.as_deref()?),
            item.is_group?, material(item.material)?, tag(item.layer?)?, item.hidden?, item.locked?,
            item.casts_shadows?, item.receives_shadows?));
        advance();
    }
    if !parent_by_slot.is_empty() { return None; }
    let placement_export = !textured_clipboard && matches!(format, ImportFormat::Stream(Release::R2020)) && warnings.is_empty();
    let view_version = if textured_clipboard { 3 } else { 2 };
    Some(format!(
        "{{\"format\":\"archita-skp-view-v{view_version}\",\"sourceVersion\":{},\"placementExport\":{},\"warnings\":{warnings:?},\"unit\":{},\"activeTag\":{},\"materials\":[{}],\"tags\":[{}],\"definitions\":[{}],\"meshes\":[{}],\"instances\":[{}],\"guides\":[{}]}}",
        quote(&model.version), placement_export,
        model.units.length_unit, model.active_layer.map(|i| i as i64).unwrap_or(-1),
        materials.join(","), tags.join(","), definitions.join(","), meshes.join(","), instances.join(","), guides.join(",")
    ))
}

fn write_view(model: &Model, format: ImportFormat, textured_clipboard: bool) -> io::Result<()> {
    let Some(view) = read_view(model, format, textured_clipboard) else { std::process::exit(3) };
    if view.len() as u64 > LIMIT { std::process::exit(VIEW_LIMIT_EXIT); }
    report_progress("write", None);
    io::stdout().lock().write_all(view.as_bytes())
}

fn clipboard_preamble(file: &[u8]) -> Option<&[u8]> {
    fn skip_header_string(file: &[u8], offset: usize) -> Option<usize> {
        let header = file.get(offset..offset + 4)?;
        if header[..3] != [0xff, 0xfe, 0xff] || header[3] == 255 {
            return None;
        }
        let end = offset + 4 + 2 * usize::from(header[3]);
        file.get(..end).map(|_| end)
    }

    let offset = skip_header_string(file, 0)?;
    let offset = skip_header_string(file, offset)? + 16; // Model GUID.
    let offset = skip_header_string(file, offset)?;
    file.get(offset..offset + 4)
}

// Clipboard-only stream files can store Paste/Transform as 13 doubles under type
// 0x14. Skpwright reads arrays of doubles, so keep every coefficient and use
// that representation before passing the archive to the strict file reader.
const CLIPBOARD_TRANSFORM_TAG: &[u8] = b"\xff\xfe\xff\x05P\0a\0s\0t\0e\0\xff\xfe\xff\x09T\0r\0a\0n\0s\0f\0o\0r\0m\0\x14";

fn clipboard_stream_model(file: &[u8]) -> Option<Cow<'_, [u8]>> {
    const COUNT: usize = 13;
    let mut matches = file.windows(CLIPBOARD_TRANSFORM_TAG.len())
        .enumerate().filter(|(_, bytes)| *bytes == CLIPBOARD_TRANSFORM_TAG);
    let Some((offset, _)) = matches.next() else { return Some(Cow::Borrowed(file)); };
    if matches.next().is_some() { return None; }
    let type_offset = offset + CLIPBOARD_TRANSFORM_TAG.len() - 1;
    let end = type_offset + 1 + COUNT * 8;
    let coefficients = file.get(type_offset + 1..end)?;
    let tail = file.get(end..)?;
    if !tail.starts_with(b"\xff\xfe\xff") { return None; }
    let mut normalized = Vec::with_capacity(file.len() + COUNT + 4);
    normalized.extend_from_slice(&file[..type_offset]);
    normalized.push(0x0b); // Attribute array.
    normalized.extend_from_slice(&(COUNT as u32).to_le_bytes());
    for coefficient in coefficients.chunks_exact(8) {
        normalized.push(0x06); // Float64 attribute.
        normalized.extend_from_slice(coefficient);
    }
    normalized.extend_from_slice(tail);
    Some(Cow::Owned(normalized))
}

fn main() -> io::Result<()> {
    #[cfg(windows)]
    if let Err(error) = process_budget::apply() {
        diagnostic!("Unable to apply Windows conversion limits: {error}");
        std::process::exit(6);
    }
    let mut arguments = std::env::args().skip(1);
    let operation = arguments.next().unwrap_or_default();
    let textured_clipboard = operation == "read-clipboard-v3";
    let clipboard_read = textured_clipboard || operation == "read-clipboard";
    let limit = match operation.as_str() {
        "read" => IMPORT_FILE_LIMIT,
        "read-clipboard" | "read-clipboard-v3" => IMPORT_FILE_LIMIT + 4,
        "write-model" | "write-clipboard" => 64 * 1024 * 1024,
        _ => LIMIT,
    };
    report_progress("read", None);
    let mut bytes = Vec::new();
    io::stdin().lock().take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit { std::process::exit(SIZE_LIMIT_EXIT); }
    report_progress("convert", None);
    if operation == "write-clipboard" {
        if arguments.next().is_some() { std::process::exit(3); }
        let file = export::write_model(&bytes, "2020").unwrap_or_else(|error| {
            diagnostic!("{error}");
            std::process::exit(3)
        });
        if file.len() as u64 + 4 > LIMIT { std::process::exit(SIZE_LIMIT_EXIT); }
        let Some(preamble) = clipboard_preamble(&file) else { std::process::exit(3); };
        report_progress("write", None);
        let mut output = io::stdout().lock();
        output.write_all(preamble)?;
        return output.write_all(&file);
    }
    let model_bytes = if clipboard_read {
        if arguments.next().is_some() { std::process::exit(3); }
        let Some(model_bytes) = bytes.get(4..) else { std::process::exit(2); };
        model_bytes
    } else {
        &bytes[..]
    };
    let normalized = if clipboard_read && detect_container(model_bytes) == Container::Stream {
        clipboard_stream_model(model_bytes).unwrap_or_else(|| std::process::exit(2))
    } else {
        Cow::Borrowed(model_bytes)
    };
    let bytes = normalized.as_ref();
    let operation = if clipboard_read { "read" } else { operation.as_str() };
    if operation == "write-model" {
        if let Some(version) = arguments.next().filter(|_| arguments.next().is_none()) {
            match export::write_model(bytes, &version) {
                Ok(file) if file.len() as u64 <= LIMIT => {
                    report_progress("write", None);
                    return io::stdout().lock().write_all(&file);
                },
                Err(error) => diagnostic!("{error}"),
                _ => diagnostic!("SKP exceeds export size limit"),
            }
        }
        std::process::exit(3);
    }
    if detect_container(bytes) == Container::Zip {
        if operation != "read" || arguments.next().is_some() {
            std::process::exit(3);
        }
        match zip_budget::check(bytes) {
            Ok(()) => {},
            Err(zip_budget::ZipBudgetError::Invalid) => std::process::exit(2),
            Err(zip_budget::ZipBudgetError::TooLarge) => {
                diagnostic!("SketchUp archive exceeds the conversion budget");
                std::process::exit(VIEW_LIMIT_EXIT);
            },
        }
        let Ok(document) = Document::open(bytes) else { std::process::exit(2) };
        if !document.revision().is_some_and(|revision| revision.number() <= Revision::NEWEST.number()) {
            diagnostic!("Unsupported ZIP model revision");
            std::process::exit(3);
        }
        if let Err(error) = document.verify(bytes) {
            diagnostic!("Archive grammar check failed: {error}");
            std::process::exit(3);
        }
        let Ok(model) = document.model() else { std::process::exit(2) };
        if let Some(diagnostic) = model.diagnostics.iter().find(|diagnostic| {
            diagnostic.is_desync() || matches!(diagnostic, Diagnostic::NewerRevision { .. })
        }) {
            diagnostic!("Incomplete model: {diagnostic:?}");
            std::process::exit(3);
        }
        return write_view(&model, ImportFormat::Zip, textured_clipboard);
    }
    let Ok(mut document) = StreamDocument::open(bytes) else { std::process::exit(2) };
    let Ok(model) = document.model() else { std::process::exit(2) };
    if let Err(error) = document.verify() {
        diagnostic!("File grammar check failed: {error}");
        std::process::exit(3);
    }
    let Some(release) = model.release() else { std::process::exit(3) };
    if operation == "read" && arguments.next().is_none() {
        if model.diagnostics.iter().any(Diagnostic::is_desync) {
            diagnostic!("Incomplete model");
            std::process::exit(3);
        }
        return write_view(&model, ImportFormat::Stream(release), textured_clipboard);
    }
    if release != Release::R2020 {
        diagnostic!("Expected SKP 2020");
        std::process::exit(3);
    }
    let axis_count = match operation {
        "write-x" => 1,
        "write-translation" | "write-placement-z" => 3,
        _ => std::process::exit(3),
    };
    let mut coordinates = std::collections::BTreeSet::new();
    let mut instances = std::collections::HashSet::new();
    let parents = model.geometry.iter().filter(|run| {
        run.def_index.is_some_and(|i| model.definition_links.iter().any(|(key, _)| *key as usize == i))
    }).flat_map(|run| run.placed.iter().filter_map(|child| child.slot))
      .collect::<std::collections::HashSet<_>>();
    while let Some(raw_pid) = arguments.next() {
        let Ok(pid) = raw_pid.parse::<u32>() else { std::process::exit(3) };
        let Some(instance) = model.instances.iter().find(|item| item.pid == pid) else { std::process::exit(3) };
        if !instances.insert(pid) || instance.locked != Some(false)
            || instance.slot.is_none_or(|slot| parents.contains(&slot))
        {
            std::process::exit(3);
        }
        let mut transform = instance.transform;
        let mut supplied = false;
        for field in 9..9 + axis_count {
            let Some(coordinate) = arguments.next() else { std::process::exit(3) };
            if axis_count == 3 && coordinate == "-" {
                continue;
            }
            let Ok(metres) = coordinate.parse::<f64>() else { std::process::exit(3) };
            transform[field] = metres / 0.0254;
            if !transform[field].is_finite() || !coordinates.insert(instance.offset + field * 8) {
                std::process::exit(3);
            }
            supplied = true;
        }
        if operation == "write-placement-z" {
            let (Some(cosine), Some(sine)) = (arguments.next(), arguments.next()) else {
                std::process::exit(3);
            };
            if cosine != "-" || sine != "-" {
                let (Ok(c), Ok(s)) = (cosine.parse::<f64>(), sine.parse::<f64>()) else {
                    std::process::exit(3);
                };
                let norm = c.hypot(s);
                if !norm.is_finite() || (norm - 1.0).abs() > 64.0 * f64::EPSILON {
                    std::process::exit(3);
                }
                for column in 0..3 {
                    let x = transform[column];
                    let y = transform[column + 3];
                    for (field, value) in [(column, c * x - s * y), (column + 3, s * x + c * y)] {
                        if !value.is_finite() {
                            std::process::exit(3);
                        }
                        if transform[field] != value {
                            transform[field] = value;
                            if !coordinates.insert(instance.offset + field * 8) {
                                std::process::exit(3);
                            }
                            supplied = true;
                        }
                    }
                }
            }
        }
        if !supplied || document.set_transform(pid, transform).is_err() {
            std::process::exit(3);
        }
    }
    if document.verify().is_err() { std::process::exit(3); }
    let output = document.write();
    if output.len() != bytes.len() || bytes.iter().zip(&output).enumerate().any(|(i, (a, b))| {
        a != b && coordinates.range(..=i).next_back().is_none_or(|offset| i - offset >= 8)
    }) {
        std::process::exit(3);
    }
    report_progress("write", None);
    io::stdout().lock().write_all(&output)
}


#[cfg(test)]
mod clipboard_tests {
    use super::{CLIPBOARD_TRANSFORM_TAG, clipboard_stream_model};

    #[test]
    fn normalizes_a_clipboard_transform_without_changing_its_coefficients() {
        let mut archive = CLIPBOARD_TRANSFORM_TAG.to_vec();
        let coefficients: Vec<_> = (0..13).map(|i| (f64::from(i) - 6.5).to_le_bytes()).collect();
        for coefficient in &coefficients {
            archive.extend_from_slice(coefficient);
        }
        let tail = [0xff, 0xfe, 0xff, 0, 7];
        archive.extend_from_slice(&tail);

        let normalized = clipboard_stream_model(&archive).unwrap();
        let start = CLIPBOARD_TRANSFORM_TAG.len() - 1;
        assert_eq!(&normalized[..start], &CLIPBOARD_TRANSFORM_TAG[..start]);
        assert_eq!(&normalized[start..start + 5], &[0x0b, 13, 0, 0, 0]);
        for (record, coefficient) in normalized[start + 5..normalized.len() - tail.len()]
            .chunks_exact(9).zip(coefficients)
        {
            assert_eq!(record[0], 0x06);
            assert_eq!(&record[1..], &coefficient);
        }
        assert!(normalized.ends_with(&tail));
        assert!(clipboard_stream_model(&archive[..archive.len() - tail.len()]).is_none());
        assert!(clipboard_stream_model(&[archive.clone(), archive].concat()).is_none());
    }
}

#[cfg(test)]
mod diagnostic_tests {
    use super::DiagnosticLine;
    use std::fmt::Write as _;

    #[test]
    fn diagnostics_are_single_line_and_bounded() {
        let mut line = DiagnosticLine::default();
        line.write_str("first\nsecond\r\u{1b}").unwrap();
        assert_eq!(line.0, "first\\nsecond\\r\\u{1b}");
        assert!(line.write_str(&"x".repeat(256)).is_err());
        assert!(line.0.len() <= 243);
    }
}
