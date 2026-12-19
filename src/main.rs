use base64::{engine::general_purpose::STANDARD, write::EncoderWriter};
use skpwright::{Container, DefinitionKind, Diagnostic, Document, Material, MeshFace, Model, Release, Revision, Side, StreamDocument, detect_container, texture_budget};
use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt::{self, Write as _};
use std::io::{self, BufRead, Read, Write};

mod export;
#[cfg(windows)]
mod process_budget;
mod zip_budget;
mod memory_budget;

macro_rules! diagnostic {
    ($($arg:tt)*) => { report_diagnostic(format_args!($($arg)*)) };
}

const LIMIT: u64 = 16 * 1024 * 1024;
// Keep the source and converted-view budgets in sync with the desktop file reader.
const SIZE_LIMIT_EXIT: i32 = 4;
const VIEW_LIMIT_EXIT: i32 = 5;

struct JsonString<'a>(&'a str);

impl fmt::Display for JsonString<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_char('"')?;
        for ch in self.0.chars() {
            match ch {
                '"' => out.write_str("\\\"")?,
                '\\' => out.write_str("\\\\")?,
                c if c <= '\u{1f}' => write!(out, "\\u{:04x}", c as u32)?,
                c => out.write_char(c)?,
            }
        }
        out.write_char('"')
    }
}

struct ViewWriter<W> {
    output: W,
    remaining: usize,
    exceeded: bool,
}

impl<W: Write> Write for ViewWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > self.remaining {
            self.exceeded = true;
            return Err(io::Error::other("converted view exceeds the output budget"));
        }
        let written = self.output.write(data)?;
        self.remaining -= written;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

impl<W: Write> ViewWriter<W> {
    fn new(output: W, limit: usize) -> Self {
        Self { output, remaining: limit, exceeded: false }
    }

    fn separate(&mut self, index: usize) -> Option<()> {
        if index != 0 { self.write_all(b",").ok()?; }
        Some(())
    }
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

fn projection_direction(face: &MeshFace, side: Side, format: ImportFormat) -> Option<[f64; 3]> {
    let texture = face.texture.as_ref()?;
    let (flags, direction) = match side {
        Side::Front => (texture.flags[0], texture.front_extra),
        Side::Back => (texture.flags[1], texture.back_extra),
    };
    let projected = match format {
        ImportFormat::Stream(_) => flags & 0x02 != 0,
        // VFF 0x2714 stores the mapping type; 0x2716 stores its direction.
        ImportFormat::Zip => matches!(flags, 2 | 3),
    };
    projected.then_some(direction)
}

fn zip_projection_frame([x, y, z]: [f64; 3]) -> ([f64; 3], [f64; 3]) {
    // SketchUp uses Y as the reference axis for nearly horizontal planes.
    let u = if x.abs() < 1e-3 && y.abs() < 1e-3 { [z, 0.0, -x] } else { [-y, x, 0.0] };
    let length = u[0].hypot(u[1]).hypot(u[2]);
    let [ux, uy, uz] = u.map(|coordinate| coordinate / length);
    ([ux, uy, uz], [y * uz - z * uy, z * ux - x * uz, x * uy - y * ux])
}

fn write_face_coordinates(out: &mut ViewWriter<impl Write>, face: &MeshFace, side: Side, material: Option<&Material>,
                          vertices: &[[f64; 3]], format: ImportFormat, homogeneous: bool) -> Option<()> {
    let Some(Material::Textured { applied_size_in: Some(size), .. }) = material else {
        return out.write_all(b"null").ok();
    };
    let projective = face.texture.as_ref().is_some_and(|texture| {
        let matrix = if side == Side::Front { &texture.front } else { &texture.back };
        matrix[2] != 0.0 || matrix[5] != 0.0
    });
    let direction = projection_direction(face, side, format);
    let mapping = if let Some(direction) = direction {
        let length = direction[0].hypot(direction[1]).hypot(direction[2]);
        if length == 0.0 || !length.is_finite() {
            diagnostic!("Invalid direction on a projected texture");
            return None;
        }
        let unit = direction.map(|coordinate| coordinate / length);
        match format {
            ImportFormat::Stream(_) => {
                let mut projected = face.clone();
                projected.normal = unit;
                projected.uv_xform(side, *size)?
            }
            ImportFormat::Zip => {
                let (u, v) = zip_projection_frame(unit);
                face.uv_xform_in_frame(side, *size, u, v)?
            }
        }
    } else {
        face.uv_xform(side, *size)?
    };
    let corners = || std::iter::once(&face.outer).chain(&face.holes).flatten();
    if projective && !homogeneous {
        // SketchUp can write rounding residue in projective coefficients of
        // affine placements. Compare the divisor over the entire face.
        let first = *vertices.get(*corners().next()? as usize)?;
        let reference = mapping.apply_homogeneous(first)[2];
        if !reference.is_finite() || reference == 0.0 { return None; }
        for &vertex in corners() {
            let q = mapping.apply_homogeneous(*vertices.get(vertex as usize)?)[2];
            if !q.is_finite() || (q / reference - 1.0).abs() > 64.0 * f64::EPSILON {
                diagnostic!("Projective texture coordinates are not supported");
                return None;
            }
        }
    }
    let metadata = homogeneous && direction.is_some();
    if let Some(direction) = direction.filter(|_| metadata) {
        write!(out, "{{\"projectionDirection\":{direction:?},\"uvq\":").ok()?;
    }
    out.write_all(b"[").ok()?;
    for (index, &vertex) in corners().enumerate() {
        let point = *vertices.get(vertex as usize)?;
        out.separate(index)?;
        if homogeneous {
            let [u, v, q] = mapping.apply_homogeneous(point);
            let uvq = [u / size.0, v / size.1, q];
            if q == 0.0 || !uvq.iter().all(|coordinate| coordinate.is_finite()) { return None; }
            write!(out, "{uvq:?}").ok()?;
        } else {
            let uv = mapping.apply(point);
            if !uv.iter().all(|coordinate| coordinate.is_finite()) { return None; }
            write!(out, "{uv:?}").ok()?;
        }
    }
    out.write_all(if metadata { b"]}" } else { b"]" }).ok()
}

fn image_resources(model: &Model, image_limit: usize) -> (HashSet<usize>, HashSet<usize>, HashSet<usize>) {
    let runs: std::collections::HashMap<_, _> = model.geometry.iter()
        .filter_map(|run| Some((run.def_index?, run))).collect();
    let mut definitions = HashSet::new();
    let mut materials = HashSet::new();
    let mut image_material_references = HashSet::new();
    let mut remaining = image_limit;
    for (index, definition) in model.definitions.iter().enumerate() {
        if definition.kind != DefinitionKind::Image {
            continue;
        }
        let Some(run) = definition.map_index.and_then(|key| runs.get(&key)) else { continue; };
        let mut required = HashSet::new();
        let valid_face = |face: &MeshFace, references: &mut HashSet<usize>, required: &mut HashSet<usize>| {
            let Some(slot) = face.front_material else { return false; };
            let Some((_, material)) = model.material_links.iter().find(|(key, _)| *key == slot) else {
                return false;
            };
            references.insert(*material);
            let supported = matches!(model.materials.get(*material), Some(Material::Textured {
                applied_size_in: Some((width, height)), image_bytes: Some(bytes), ..
            }) if bytes.len() <= image_limit &&
                (bytes.starts_with(b"\x89PNG\r\n\x1a\n") || bytes.starts_with(b"\xff\xd8\xff")) &&
                (1e-6..=1e6).contains(&(width * 0.0254)) &&
                (1e-6..=1e6).contains(&(height * 0.0254)));
            if supported {
                required.insert(*material);
            }
            supported
        };
        let mut valid = !run.mesh.faces.is_empty();
        for face in &run.mesh.faces {
            valid &= valid_face(face, &mut image_material_references, &mut required);
        }
        if !valid {
            continue;
        }
        let Some(added_bytes) = required.difference(&materials).try_fold(0usize, |total, &i| {
            let bytes = match &model.materials[i] {
                Material::Textured { image_bytes: Some(bytes), .. } => bytes.len(),
                _ => 0,
            };
            total.checked_add(bytes)
        }) else { continue; };
        if added_bytes > remaining {
            continue;
        }
        remaining -= added_bytes;
        materials.extend(required);
        definitions.insert(index);
    }
    (definitions, materials, image_material_references)
}

// Preserve the Dynamic Components dictionary without interpreting its
// SketchUp-specific formula language in the transport process.
fn dynamic_value(value: &skpwright::Value) -> Option<serde_json::Value> {
    use skpwright::Value;
    use serde_json::Value as Json;
    Some(match value {
        Value::Text(value) => Json::String(value.clone()),
        Value::Int(value) => Json::from(*value),
        Value::Double(value) => Json::Number(serde_json::Number::from_f64(*value)?),
        Value::Float(value) => Json::Number(serde_json::Number::from_f64(f64::from(*value))?),
        Value::Bool(value) => Json::Bool(*value),
        Value::Nil => Json::Null,
        Value::Array(values) => Json::Array(values.iter().filter_map(dynamic_value).collect()),
        _ => return None,
    })
}

fn write_dynamic_components(
    out: &mut ViewWriter<impl Write>, model: &Model, definition_indices: &[Option<usize>], modern: bool,
) -> Option<()> {
    use skpwright::Owner;
    let key = |slot: Option<usize>, pid: u32| -> Option<usize> {
        if modern { (pid != 0).then_some(pid as usize) } else { slot }
    };
    let instances: std::collections::HashMap<_, _> = model.instances.iter().enumerate()
        .filter_map(|(index, instance)| Some((key(instance.slot, instance.pid)?, index)))
        .collect();
    let mut count = 0;
    for attributes in &model.dictionaries {
        let owner = match attributes.owner {
            Owner::Definition(index) => definition_indices.get(index).copied().flatten().map(|i| ("definition", i)),
            Owner::Instance(run, index) => model.geometry.get(run)
                .and_then(|run| run.placed.get(index))
                .and_then(|placed| key(placed.slot, placed.pid))
                .and_then(|key| instances.get(&key).copied())
                .map(|i| ("instance", i)),
            _ => None,
        };
        let Some((kind, index)) = owner else { continue; };
        for dictionary in &attributes.dictionaries {
            if !dictionary.name.eq_ignore_ascii_case("dynamic_attributes") { continue; }
            if count == 0 { out.write_all(b",\"dynamicComponents\":[").ok()?; }
            out.separate(count)?;
            count += 1;
            write!(out, "[\"{kind}\",{index},{{").ok()?;
            let mut field = 0;
            for (name, value) in &dictionary.entries {
                let Some(value) = dynamic_value(value) else { continue; };
                out.separate(field)?;
                field += 1;
                write!(out, "{}:", JsonString(name)).ok()?;
                serde_json::to_writer(&mut *out, &value).ok()?;
            }
            out.write_all(b"}]").ok()?;
        }
    }
    if count > 0 { out.write_all(b"]").ok()?; }
    Some(())
}

fn read_view(out: &mut ViewWriter<impl Write>, model: &Model, format: ImportFormat, view_version: u8, file_import: bool, source_corner_limit: usize, image_limit: usize) -> Option<()> {
    let modern = matches!(format, ImportFormat::Zip);
    let legacy_file_import = file_import && !modern;
    let textured_clipboard = view_version >= 3 && !file_import;
    let homogeneous = view_version >= 5;
    let (image_definitions, image_materials, image_material_references) = if file_import && view_version >= 3 {
        image_resources(model, image_limit)
    } else {
        (HashSet::new(), HashSet::new(), HashSet::new())
    };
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
    if !model.classifications.is_empty() || !model.features.is_empty() ||
        (legacy_file_import && model.geometry.iter().any(|run| !run.relationships.is_empty())) {
        warnings.push("metadata");
    }
    if model.units.length_unit > 4 {
        diagnostic!("Unsupported document settings: unit={}, omissions={warnings:?}", model.units.length_unit);
        return None;
    }
    if !matches!(format, ImportFormat::Stream(Release::R2020)) {
        warnings.push("presentation");
    }
    write!(out, "{{\"format\":\"archita-skp-view-v{view_version}\",\"sourceVersion\":{},\"unit\":{},\"activeTag\":{},\"materials\":[",
        JsonString(&model.version), model.units.length_unit, model.active_layer.map(|i| i as i64).unwrap_or(-1)).ok()?;
    for (index, material) in model.materials.iter().enumerate() {
        out.separate(index)?;
        match material {
            Material::Solid { name, rgba, opacity, .. } => {
                if !(0.0..=1.0).contains(opacity) { diagnostic!("Invalid material opacity"); return None; }
                let color = [rgba[0], rgba[1], rgba[2], 255];
                write!(out, "[{},{color:?}", JsonString(name)).ok()?;
                if *opacity != 1.0 { write!(out, ",{opacity}").ok()?; }
                out.write_all(b"]").ok()?;
            }
            Material::Textured { name, applied_size_in: Some((width, height)), image_bytes: Some(image),
                avg_rgba, texture_avg_rgba, colorized, colorize_type, opacity, .. }
                if textured_clipboard || homogeneous || image_materials.contains(&index) => {
                let mime = if image.starts_with(b"\x89PNG\r\n\x1a\n") { "image/png" }
                    else if image.starts_with(b"\xff\xd8\xff") { "image/jpeg" }
                    else { diagnostic!("Unsupported texture image format"); return None; };
                let (width, height) = (width * 0.0254, height * 0.0254);
                if !(1e-6..=1e6).contains(&width) || !(1e-6..=1e6).contains(&height)
                    || !(0.0..=1.0).contains(opacity) || image.len() > image_limit
                {
                    diagnostic!("Invalid texture dimensions, opacity or size");
                    return None;
                }
                let rgba = avg_rgba.unwrap_or([255; 4]);
                let color = [rgba[0], rgba[1], rgba[2], 255];
                write!(out, "[{},{color:?},{opacity},{{\"mediaType\":\"{mime}\",\"image\":\"", JsonString(name)).ok()?;
                let mut encoded = EncoderWriter::new(&mut *out, &STANDARD);
                let result = encoded.write_all(image).and_then(|_| encoded.finish().map(|_| ()));
                drop(encoded);
                result.ok()?;
                write!(out, "\",\"width\":{width},\"height\":{height},\"colorization\":").ok()?;
                let colorization = colorized.then(|| serde_json::json!({
                    "type": colorize_type,
                    "target": avg_rgba,
                    "source": texture_avg_rgba,
                }));
                serde_json::to_writer(&mut *out, &colorization).ok()?;
                if image_materials.contains(&index) {
                    out.write_all(b",\"placedImage\":true").ok()?;
                }
                out.write_all(b"}]").ok()?;
            }
            Material::Textured { name, avg_rgba, opacity, .. }
                if legacy_file_import || image_material_references.contains(&index) => {
                if !(0.0..=1.0).contains(opacity) { diagnostic!("Invalid material opacity"); return None; }
                if !warnings.contains(&"textures") {
                    warnings.push("textures");
                }
                let rgba = avg_rgba.unwrap_or([255; 4]);
                let color = [rgba[0], rgba[1], rgba[2], 255];
                write!(out, "[{},{color:?},{opacity}]", JsonString(name)).ok()?;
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
    out.write_all(b"],\"tags\":[").ok()?;
    for (index, item) in model.layers.iter().enumerate() {
        out.separate(index)?;
        write!(out, "[{},{},{:?}]", JsonString(&item.name), item.visible, item.rgba).ok()?;
    }
    out.write_all(b"],\"definitions\":[").ok()?;
    let mut definition_indices = Vec::with_capacity(model.definitions.len());
    let mut written_definitions = 0;
    for (index, item) in model.definitions.iter().enumerate() {
        let group = match item.kind {
            DefinitionKind::Component => false,
            DefinitionKind::Group => true,
            DefinitionKind::Image if image_definitions.contains(&index) => false,
            DefinitionKind::Image if file_import => {
                if !warnings.contains(&"images") {
                    warnings.push("images");
                }
                definition_indices.push(None);
                continue;
            }
            DefinitionKind::Image => {
                diagnostic!("Unsupported image definition");
                return None;
            }
        };
        definition_indices.push(Some(written_definitions));
        out.separate(written_definitions)?;
        written_definitions += 1;
        write!(out, "[{},{},{}", JsonString(&item.name), JsonString(&item.description), group).ok()?;
        if image_definitions.contains(&index) {
            out.write_all(b",true").ok()?;
        }
        out.write_all(b"]").ok()?;
    }
    let source_definition = |reference: usize| -> Option<usize> {
        model.definition_links.iter().find(|(key, _)| *key as usize == reference).map(|(_, index)| *index)
    };
    let definition = |reference: usize| -> Option<usize> {
        *definition_indices.get(source_definition(reference)?)?
    };
    out.write_all(b"],\"guides\":[").ok()?;
    for (index, guide) in model.guides.iter().enumerate() {
        if guide.bounds != [-1e30, 1e30] || guide.stipple != 0xffff {
            diagnostic!("Unsupported guide bounds or stipple");
            return None;
        }
        let owner = match guide.def_index {
            Some(reference) => definition(reference)? as i64,
            None => -1,
        };
        out.separate(index)?;
        write!(out, "[{owner},{:?},{:?},{},{},{},{},{}]", guide.point_m, guide.direction,
            guide.hidden, tag(guide.layer)?, material(guide.material)?, guide.casts_shadows, guide.receives_shadows).ok()?;
    }
    out.write_all(b"],\"meshes\":[").ok()?;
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
    let mut written_runs = 0;
    let mut omitted_images = 0;
    let mut omitted_faces = 0;
    let mut image_placements = Vec::new();
    for run in &model.geometry {
        let is_image = run.def_index.and_then(source_definition)
            .is_some_and(|index| image_definitions.contains(&index));
        let owner = match run.def_index {
            Some(reference) => match definition_indices.get(source_definition(reference)?)? {
                Some(index) => *index as i64,
                None => continue,
            },
            None => -1,
        };
        if owner == -1 { root_count += 1; }
        let placed_images = run.images.len().max(run.topology.images_placed);
        if !run.sections.is_empty() || !run.polylines.is_empty()
            || (!file_import && placed_images != 0)
            || (!legacy_file_import && !run.relationships.is_empty())
        {
            diagnostic!("Unsupported entity list: sections={}, polylines={}, images={}, relations={}",
                run.sections.len(), run.polylines.len(),
                run.images.len().max(run.topology.images_placed), run.relationships.len());
            return None;
        }
        omitted_images += placed_images - run.images.len();
        for image in &run.images {
            match definition(image.defref as usize) {
                Some(target) => image_placements.push((owner, target, image)),
                None => omitted_images += 1,
            }
        }
        for child in &run.placed {
            if parent_by_slot.insert(placement_key(child.slot, child.pid)?, owner).is_some() { return None; }
        }
        out.separate(written_runs)?;
        written_runs += 1;
        write!(out, "[{owner},{:?},[", run.mesh.vertices).ok()?;
        if run.curves.len() > run.mesh.edges.len() { return None; }
        let mut members = vec![0; run.curves.len()];
        for (index, edge) in run.mesh.edges.iter().enumerate() {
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
            out.separate(index)?;
            write!(out, "[{},{},{},{},{},{},{},{},{}]",
                edge.v0, edge.v1, edge.hidden, edge.casts_shadows, edge.receives_shadows,
                tag(edge.layer)?, edge.soft, edge.smooth, curve_index).ok()?;
            advance();
        }
        out.write_all(b"],[").ok()?;
        let mut written_faces = 0;
        for face in &run.mesh.faces {
            let ring_limit = if view_version >= 4 { source_corner_limit } else { 128 };
            let rings = || std::iter::once(&face.outer).chain(&face.holes);
            let boundary_size = rings().try_fold(0_usize, |count, ring| count.checked_add(ring.len()));
            if rings().any(|ring| !(3..=ring_limit).contains(&ring.len())) ||
                (view_version >= 4 && boundary_size.is_none_or(|count| count > ring_limit))
            {
                if legacy_file_import {
                    omitted_faces += 1;
                    if !warnings.contains(&"faces") {
                        warnings.push("faces");
                    }
                    advance();
                    continue;
                }
                diagnostic!("Unsupported face: outer={}, largest hole={}", face.outer.len(),
                    face.holes.iter().map(Vec::len).max().unwrap_or(0));
                return None;
            }
            let front = material(face.front_material)?;
            let use_front_on_back = is_image && matches!(face.back_material, None | Some(0));
            let back = if use_front_on_back { front } else { material(face.back_material)? };
            out.separate(written_faces)?;
            written_faces += 1;
            write!(out, "[{:?},{front},{back},{},{},{},{},{:?}", face.outer, face.hidden,
                face.casts_shadows, face.receives_shadows, tag(face.layer)?, face.holes).ok()?;
            if textured_clipboard || homogeneous || is_image {
                let material_at = |index: i64| model.materials.get(index as usize);
                let front_material = material_at(front);
                let back_material = material_at(back);
                if [front_material, back_material].iter().any(|material|
                    matches!(material, Some(Material::Textured { applied_size_in: Some(_), .. })))
                {
                    out.write_all(b",[").ok()?;
                    write_face_coordinates(out, face, Side::Front, front_material, &run.mesh.vertices, format, homogeneous)?;
                    out.write_all(b",").ok()?;
                    let back_side = if use_front_on_back { Side::Front } else { Side::Back };
                    write_face_coordinates(out, face, back_side, back_material, &run.mesh.vertices, format, homogeneous)?;
                    out.write_all(b"]").ok()?;
                }
            }
            out.write_all(b"]").ok()?;
            advance();
        }
        out.write_all(b"],[").ok()?;
        for (index, (curve, actual)) in run.curves.iter().zip(members).enumerate() {
            if actual == 0 || actual != curve.members { return None; }
            out.separate(index)?;
            let Some(arc) = &curve.arc else {
                out.write_all(b"null").ok()?;
                continue;
            };
            let sweep = arc.end_rad - arc.start_rad;
            if !arc.radius_m.is_finite() || arc.radius_m <= 0.0 || !sweep.is_finite()
                || sweep == 0.0 || sweep.abs() > std::f64::consts::TAU + 1e-12
            {
                return None;
            }
            let x_axis = arc.x_axis_m.map(|coordinate| coordinate / arc.radius_m);
            write!(out, "[{:?},{:?},{x_axis:?},{},{},{sweep}]",
                arc.center_m, arc.normal, arc.radius_m, arc.start_rad).ok()?;
        }
        out.write_all(b"],[").ok()?;
        for (index, point) in run.guide_points.iter().enumerate() {
            out.separate(index)?;
            write!(out, "[{:?},{:?},{},{},{},{},{},{}]", point.point_m, point.anchor_m, point.flag,
                point.hidden, tag(point.layer)?, material(point.material)?, point.casts_shadows, point.receives_shadows).ok()?;
        }
        out.write_all(b"]]").ok()?;
        advance();
    }
    if root_count != 1 { diagnostic!("Expected one root entity list, got {root_count}"); return None; }
    out.write_all(b"],\"instances\":[").ok()?;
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
        out.separate(index)?;
        write!(out, "[{owner},{},{},{},{},{transform:?},{},{},{},{},{},{}]",
            definition(item.defref as usize)?, pid, JsonString(item.name.as_deref()?),
            item.is_group?, material(item.material)?, tag(item.layer?)?, item.hidden?, item.locked?,
            item.casts_shadows?, item.receives_shadows?).ok()?;
        advance();
    }
    if !parent_by_slot.is_empty() { return None; }
    let has_placed_images = !image_placements.is_empty();
    for (index, (owner, target, image)) in image_placements.into_iter().enumerate() {
        let t = image.transform;
        let pid = if has_persistent_ids { image.pid } else { u32::try_from(model.instances.len() + index + 1).ok()? };
        if pid == 0 || t[12] != 1.0 || !t.iter().all(|v| v.is_finite()) { return None; }
        let transform = [t[0], t[3], t[6], 0.0, t[1], t[4], t[7], 0.0, t[2], t[5], t[8],
            0.0, t[9] / skpwright::INCH, t[10] / skpwright::INCH, t[11] / skpwright::INCH, 1.0];
        out.separate(model.instances.len() + index)?;
        write!(out, "[{owner},{target},{pid},\"\",false,{transform:?},-1,{},{},false,{},{}]",
            tag(image.layer)?, image.hidden, image.casts_shadows, image.receives_shadows).ok()?;
    }
    if omitted_images != 0 && !warnings.contains(&"images") {
        warnings.push("images");
    }
    if omitted_images != 0 || omitted_faces != 0 {
        diagnostic!("Placed images omitted: {omitted_images}; faces with unsupported boundaries omitted: {omitted_faces}");
    }
    let placement_export = !textured_clipboard && !has_placed_images &&
        matches!(format, ImportFormat::Stream(Release::R2020)) && warnings.is_empty();
    write!(out, "],\"placementExport\":{placement_export},\"warnings\":{warnings:?}").ok()?;
    write_dynamic_components(out, model, &definition_indices, modern)?;
    out.write_all(b"}").ok()
}

fn write_view(model: &Model, format: ImportFormat, view_version: u8, file_import: bool, budget: memory_budget::ImportBudget) -> io::Result<()> {
    let limit = budget.view;
    let stdout = io::stdout().lock();
    let mut view = ViewWriter::new(io::BufWriter::with_capacity(256 * 1024, stdout), limit);
    if read_view(&mut view, model, format, view_version, file_import,
        budget.corners, budget.image).is_none() {
        if view.exceeded {
            diagnostic!("Converted view exceeds the output budget");
            std::process::exit(VIEW_LIMIT_EXIT);
        }
        std::process::exit(3);
    }
    report_progress("write", None);
    view.flush()
}

// Reading the file is bounded even when stdin has no known size. In particular,
// EOF at exactly the limit does not require the buffer to grow beyond the limit.
fn read_file_source(mut input: impl BufRead, limit: usize) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    loop {
        let chunk = input.fill_buf()?;
        if chunk.is_empty() {
            return Ok(Some(bytes));
        }
        if chunk.len() > limit - bytes.len() {
            return Ok(None);
        }
        let size = bytes.len() + chunk.len();
        if size > bytes.capacity() {
            let capacity = size.max(bytes.capacity().saturating_mul(2)).min(limit);
            bytes.try_reserve_exact(capacity - bytes.len()).map_err(io::Error::other)?;
        }
        bytes.extend_from_slice(chunk);
        let count = chunk.len();
        input.consume(count);
    }
}

fn texture_limited<T>(budget: memory_budget::ImportBudget, read: impl FnOnce() -> T) -> T {
    texture_budget::with_limits(budget.image, budget.image, read).unwrap_or_else(|error| {
        diagnostic!("{error}");
        std::process::exit(VIEW_LIMIT_EXIT);
    })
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

fn export_failure(error: String) -> ! {
    diagnostic!("{error}");
    let status = if error.contains(skpwright::output_budget::LIMIT_MESSAGE) { SIZE_LIMIT_EXIT } else { 3 };
    std::process::exit(status)
}

fn main() -> io::Result<()> {
    let mut arguments = std::env::args().skip(1);
    let operation = arguments.next().unwrap_or_default();
    let file_read = matches!(operation.as_str(), "read" | "read-uvq");
    let budget = memory_budget::ImportBudget::from_available(memory_budget::available_physical()?);
    #[cfg(windows)]
    let _process_budget = process_budget::ProcessBudget::apply(file_read, budget.working).unwrap_or_else(|error| {
        diagnostic!("Unable to apply Windows conversion limits: {error}");
        std::process::exit(6);
    });
    if operation == "probe-uvq" {
        return io::stdout().lock().write_all(b"arkita-skp-uvq-v1");
    }
    let view_version = match operation.as_str() {
        "read-uvq" | "read-clipboard-v5" => 5,
        "read-clipboard-v4" => 4,
        "read-clipboard-v3" => 3,
        _ => 2,
    };
    let clipboard_read = operation.starts_with("read-clipboard");
    let limit = match operation.as_str() {
        "read-clipboard" | "read-clipboard-v3" | "read-clipboard-v4" | "read-clipboard-v5" => budget.input.saturating_add(4) as u64,
        "write-model" | "write-clipboard" => 64 * 1024 * 1024,
        _ => LIMIT,
    };
    report_progress("read", None);
    let bytes = if file_read || clipboard_read {
        let limit = if clipboard_read { budget.input.saturating_add(4) } else { budget.input };
        read_file_source(io::stdin().lock(), limit)?.unwrap_or_else(|| std::process::exit(SIZE_LIMIT_EXIT))
    } else {
        let mut bytes = Vec::new();
        io::stdin().lock().take(limit + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit { std::process::exit(SIZE_LIMIT_EXIT); }
        bytes
    };
    report_progress("convert", None);
    if operation == "write-clipboard" {
        if arguments.next().is_some() { std::process::exit(3); }
        let file = export::write_model(&bytes, "2020", LIMIT as usize - 4)
            .unwrap_or_else(|error| export_failure(error));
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
    let operation = if clipboard_read || operation == "read-uvq" { "read" } else { operation.as_str() };
    if operation == "write-model" {
        if let Some(version) = arguments.next().filter(|_| arguments.next().is_none()) {
            match export::write_model(bytes, &version, LIMIT as usize) {
                Ok(file) => {
                    report_progress("write", None);
                    return io::stdout().lock().write_all(&file);
                },
                Err(error) => export_failure(error),
            }
        }
        std::process::exit(3);
    }
    if detect_container(bytes) == Container::Zip {
        if operation != "read" || arguments.next().is_some() {
            std::process::exit(3);
        }
        match zip_budget::check(bytes, budget) {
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
        let Ok(model) = texture_limited(budget, || document.model()) else { std::process::exit(2) };
        drop(document);
        if let Some(diagnostic) = model.diagnostics.iter().find(|diagnostic| {
            diagnostic.is_desync() || matches!(diagnostic, Diagnostic::NewerRevision { .. })
        }) {
            diagnostic!("Incomplete model: {diagnostic:?}");
            std::process::exit(3);
        }
        let version = if !clipboard_read && view_version < 4 && model.geometry.iter().any(|run| !run.images.is_empty()) { 4 } else { view_version };
        return write_view(&model, ImportFormat::Zip, version, !clipboard_read, budget);
    }
    if operation == "read" && !clipboard_read && arguments.next().is_none() {
        if detect_container(bytes) != Container::Stream {
            std::process::exit(2)
        }
        let Some((version, _)) = skpwright::header_info(bytes) else {
            std::process::exit(2)
        };
        if !Release::of_version(&version).is_some_and(Release::grammar) {
            diagnostic!("Unsupported stream release");
            std::process::exit(3)
        }
        fn file_textures<T>(budget: memory_budget::ImportBudget, read: impl FnOnce() -> T) -> T {
            texture_budget::with_limits(budget.image, budget.image, read)
                .unwrap_or_else(|error| {
                    diagnostic!("{error}");
                    std::process::exit(VIEW_LIMIT_EXIT)
                })
        }
        if let Err(error) = file_textures(budget, || StreamDocument::verify_bytes(bytes)) {
            diagnostic!("File grammar check failed: {error}");
            std::process::exit(2);
        }
        let model = match file_textures(budget, || Model::parse(bytes)) {
            Ok(model) => model,
            Err(error) => {
                diagnostic!("Stream model cannot be read: {error}");
                std::process::exit(2)
            }
        };
        let Some(release) = model.release() else { std::process::exit(3) };
        if model.diagnostics.iter().any(Diagnostic::is_desync) {
            diagnostic!("Incomplete model");
            std::process::exit(3);
        }
        return write_view(&model, ImportFormat::Stream(release), view_version.max(4), true, budget);
    }
    let Ok(mut document) = texture_limited(budget, || StreamDocument::open(bytes)) else { std::process::exit(2) };
    let Ok(model) = texture_limited(budget, || document.model()) else { std::process::exit(2) };
    if let Err(error) = texture_limited(budget, || document.verify()) {
        diagnostic!("File grammar check failed: {error}");
        std::process::exit(3);
    }
    let Some(release) = model.release() else { std::process::exit(3) };
    if operation == "read" && arguments.next().is_none() {
        if model.diagnostics.iter().any(Diagnostic::is_desync) {
            diagnostic!("Incomplete model");
            std::process::exit(3);
        }
        return write_view(&model, ImportFormat::Stream(release), view_version, false, budget);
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
    if texture_limited(budget, || document.verify()).is_err() { std::process::exit(3); }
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
mod file_view_tests {
    use super::*;
    use base64::Engine;
    use skpwright::{Definition, FaceTexture, GeometryRun, ImagePlacement, MeshEdge, PlacedInstance};

    fn placed_image_model(png: &str) -> Model {
        let mut model = Model::default();
        model.materials.push(Material::Textured {
            name: "Transparent image".into(),
            texture: Some("fixture.png".into()),
            applied_size_in: Some((2. * skpwright::INCH, 3. * skpwright::INCH)),
            jpeg_quality: None,
            image_bytes: Some(std::sync::Arc::new(STANDARD.decode(png).unwrap())),
            avg_rgba: Some([255; 4]),
            colorized: false,
            texture_avg_rgba: Some([255; 4]),
            colorize_type: 0,
            opacity: 1.0,
        });
        model.material_links.push((1, 0));
        model.definitions = vec![
            Definition { kind: DefinitionKind::Image, name: "Picture".into(), map_index: Some(10), ..Default::default() },
            Definition { name: "Nested picture".into(), map_index: Some(20), ..Default::default() },
        ];
        model.definition_links = vec![(10, 0), (20, 1)];
        let horizontal = [1., 0., 0., 0., 1., 0., 0., 0., 1., 2. * skpwright::INCH, 0., 0., 1.];
        let vertical = [1., 0., 0., 0., 0., 1., 0., -1., 0., 0., 3. * skpwright::INCH, 0., 1.];
        let image = |pid, transform| ImagePlacement {
            pid, defref: 10, transform, hidden: false, layer: 0, casts_shadows: false, receives_shadows: true,
        };
        let mut picture = GeometryRun { def_index: Some(10), ..Default::default() };
        picture.mesh.vertices = vec![[0.,0.,0.], [2.,0.,0.], [2.,3.,0.], [0.,3.,0.]];
        picture.mesh.edges = [(0,1), (1,2), (2,3), (3,0)].into_iter().enumerate()
            .map(|(i, (v0, v1))| MeshEdge { pid: 100 + i as u32, v0, v1, ..Default::default() }).collect();
        picture.mesh.faces.push(MeshFace {
            pid: 200, outer: vec![0, 1, 2, 3], front_material: Some(1), ..Default::default()
        });
        let nested = GeometryRun { def_index: Some(20), images: vec![image(301, vertical)], ..Default::default() };
        let root = GeometryRun {
            images: vec![image(300, horizontal)],
            placed: vec![PlacedInstance { pid: 302, defref: 20, transform: horizontal, ..Default::default() }],
            ..Default::default()
        };
        model.geometry = vec![root, picture, nested];
        model
    }

    #[test]
    fn placed_png_round_trips_in_stream_and_zip_with_both_orientations() {
        let png = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAFElEQVR4nGP4z8DwHwgbGMA0EAAAP9cIeY8TiooAAAAASUVORK5CYII=";
        let model = placed_image_model(png);
        for (format, bytes) in [
            (ImportFormat::Stream(Release::R2020), StreamDocument::from_model(&model, Release::R2020).unwrap().write()),
            (ImportFormat::Zip, Document::from_model(&model).unwrap().write().unwrap()),
        ] {
            if let Some(directory) = std::env::var_os("ARKITA_PLACED_IMAGE_FIXTURES") {
                let name = match format {
                    ImportFormat::Stream(_) => "placed-image-2020.skp",
                    ImportFormat::Zip => "placed-image-2026.skp",
                };
                std::fs::write(std::path::Path::new(&directory).join(name), &bytes).unwrap();
            }
            let parsed = Model::parse(&bytes).unwrap();
            let mut out = ViewWriter::new(Vec::new(), 32768);
            assert!(read_view(&mut out, &parsed, format, 4, true, 2048, texture_budget::MAX_IMAGE_BYTES).is_some());
            let view: serde_json::Value = serde_json::from_slice(&out.output).unwrap();
            let expected_warnings = if matches!(format, ImportFormat::Zip) {
                serde_json::json!(["presentation"])
            } else {
                serde_json::json!([])
            };
            assert_eq!(view["warnings"], expected_warnings);
            let texture = &view["materials"][0][3];
            assert_eq!(texture["placedImage"], true);
            assert_eq!(texture["mediaType"], "image/png");
            assert_eq!(texture["image"], png);
            let picture = view["definitions"].as_array().unwrap().iter().position(|row| row[3] == true).unwrap();
            let face = &view["meshes"].as_array().unwrap().iter().find(|row| row[0] == picture).unwrap()[3][0];
            let uv = face[8][0].as_array().unwrap();
            assert!(uv.iter().any(|uv| (uv[0].as_f64().unwrap() - 1.).abs() < 1e-8));
            assert!(uv.iter().any(|uv| (uv[1].as_f64().unwrap() - 1.).abs() < 1e-8));
            let placements: Vec<_> = view["instances"].as_array().unwrap().iter().filter(|row| row[1] == picture).collect();
            assert_eq!(placements.len(), 2);
            let root = placements.iter().find(|row| row[0] == -1).unwrap();
            assert_eq!(root[5][12], 2.);
            let nested = placements.iter().find(|row| row[0] != -1).unwrap();
            assert_eq!(nested[5][6], -1.);
            assert_eq!(nested[5][9], 1.);
            assert_eq!(nested[5][13], 3.);
        }
    }

    #[test]
    fn zip_projection_round_trips_both_sides_without_guessing_from_uvq() {
        let png = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAFElEQVR4nGP4z8DwHwgbGMA0EAAAP9cIeY8TiooAAAAASUVORK5CYII=";
        let mut model = placed_image_model(png);
        if let Material::Textured { applied_size_in, .. } = &mut model.materials[0] {
            *applied_size_in = Some((2., 3.));
        }
        model.definitions.clear();
        model.definition_links.clear();
        let mut root = model.geometry.remove(1);
        root.def_index = None;
        for point in &mut root.mesh.vertices {
            *point = point.map(|coordinate| coordinate / skpwright::INCH);
        }
        let face = &mut root.mesh.faces[0];
        face.back_material = face.front_material;
        let matrix = [1., 0., 0.125, 0., 1., 0., 0., 0., 1.];
        face.texture = Some(Box::new(FaceTexture {
            front: matrix,
            back: matrix,
            front_extra: [0., 0.6, 0.8],
            back_extra: [0., 0., -1.],
            front_pins: Vec::new(),
            back_pins: Vec::new(),
            flags: [3, 2],
        }));
        model.geometry = vec![root];
        for flags in [[3, 2], [1, 0]] {
            model.geometry[0].mesh.faces[0].texture.as_mut().unwrap().flags = flags;
            let bytes = Document::from_model(&model).unwrap().write().unwrap();
            Document::open(&bytes).unwrap().verify(&bytes).unwrap();
            if flags == [3, 2] {
                if let Some(path) = std::env::var_os("ARKITA_TEST_WRITE_ZIP_PROJECTION") {
                    std::fs::write(path, &bytes).unwrap();
                }
            }
            let parsed = Model::parse(&bytes).unwrap();
            let mut out = ViewWriter::new(Vec::new(), 32768);
            assert!(read_view(&mut out, &parsed, ImportFormat::Zip, 5, true, 2048, texture_budget::MAX_IMAGE_BYTES).is_some());
            let view: serde_json::Value = serde_json::from_slice(&out.output).unwrap();
            let data = &view["meshes"][0][3][0][8];
            let [front, back] = if flags == [3, 2] {
                assert_eq!(data[0]["projectionDirection"], serde_json::json!([0., 0.6, 0.8]));
                assert_eq!(data[1]["projectionDirection"], serde_json::json!([0., 0., -1.]));
                [&data[0]["uvq"], &data[1]["uvq"]]
            } else {
                assert!(data[0].is_array() && data[1].is_array());
                [&data[0], &data[1]]
            };
            for (coordinates, last_uvq) in if flags == [3, 2] {
                [(front, [-1., -0.8, 1.25]), (back, [-1., 1., 1.25])]
            } else {
                [(front, [1., 1., 0.75]), (back, [1., 1., 0.75])]
            } {
                assert_eq!(coordinates.as_array().unwrap().len(), 4);
                for (value, expected) in coordinates[2].as_array().unwrap().iter().zip(last_uvq) {
                    assert!((value.as_f64().unwrap() - expected).abs() < 1e-10,
                        "expected {last_uvq:?}, got {}", coordinates[2]);
                }
            }
        }
        let (u, _) = zip_projection_frame([0., 0.00085, (1.0_f64 - 0.00085_f64.powi(2)).sqrt()]);
        assert_eq!(u, [1., 0., 0.]);
    }

    #[test]
    fn dynamic_dictionaries_follow_definitions_and_placements_in_both_formats() {
        use skpwright::{Attributes, Dictionary, Owner, Value};
        let identity = [1.,0.,0.,0.,1.,0.,0.,0.,1.,0.,0.,0.,1.];
        let mut model = Model::default();
        model.definitions = vec![
            Definition { name: "Fixture".into(), map_index: Some(10), ..Default::default() },
            Definition { name: "Nested".into(), map_index: Some(20), ..Default::default() },
        ];
        model.definition_links = vec![(10,0),(20,1)];
        let root = GeometryRun { placed: vec![PlacedInstance { pid: 101, defref: 10, transform: identity, ..Default::default() }], ..Default::default() };
        let parent = GeometryRun { def_index: Some(10), placed: vec![
            PlacedInstance { pid: 102, defref: 20, transform: identity, ..Default::default() },
            PlacedInstance { pid: 103, defref: 20, transform: identity, hidden: true, ..Default::default() },
        ], ..Default::default() };
        let mut child = GeometryRun { def_index: Some(20), ..Default::default() };
        child.mesh.vertices = vec![[0.,0.,0.],[1.,0.,0.],[0.,1.,0.]];
        child.mesh.edges = [(0,1),(1,2),(2,0)].into_iter().enumerate()
            .map(|(i,(v0,v1))| MeshEdge { pid: 200+i as u32, v0,v1,..Default::default() }).collect();
        child.mesh.faces.push(MeshFace { pid: 203, outer: vec![0,1,2], ..Default::default() });
        model.geometry = vec![root,parent,child];
        let attrs = |owner, entries| Attributes { owner, dictionaries: vec![Dictionary { name: "dynamic_attributes".into(), entries, ..Default::default() }] };
        model.dictionaries = vec![
            attrs(Owner::Definition(0), vec![("_name".into(),Value::Text("Fixture".into())),("_lengthunits".into(),Value::Text("CENTIMETERS".into())),("leny".into(),Value::Double(10.)),("_leny_access".into(),Value::Text("LIST".into())),("_leny_options".into(),Value::Text("&25.4%20cm=10&50.8%20cm=20&".into()))]),
            attrs(Owner::Instance(1,0), vec![("_name".into(),Value::Text("Nested".into())),("_lengthunits".into(),Value::Text("CENTIMETERS".into())),("hidden".into(),Value::Int(0)),("_hidden_formula".into(),Value::Text("Fixture!LenY=50.8".into()))]),
            attrs(Owner::Instance(1,1), vec![("_name".into(),Value::Text("Second".into())),("_lengthunits".into(),Value::Text("CENTIMETERS".into())),("hidden".into(),Value::Int(1)),("_hidden_formula".into(),Value::Text("Fixture!LenY=25.4".into()))]),
        ];
        for (format, bytes) in [
            (ImportFormat::Stream(Release::R2020), StreamDocument::from_model(&model, Release::R2020).unwrap().write()),
            (ImportFormat::Zip, Document::from_model(&model).unwrap().write().unwrap()),
        ] {
            let parsed = Model::parse(&bytes).unwrap();
            let mut out = ViewWriter::new(Vec::new(),32768);
            assert!(read_view(&mut out,&parsed,format,5,true,2048,texture_budget::MAX_IMAGE_BYTES).is_some());
            let view: serde_json::Value = serde_json::from_slice(&out.output).unwrap();
            let rows = view["dynamicComponents"].as_array().unwrap();
            let definition = rows.iter().find(|row| row[0]=="definition").unwrap();
            assert_eq!(view["definitions"][definition[1].as_u64().unwrap() as usize][0],"Fixture");
            assert_eq!(definition[2]["leny"],10.);
            let instance = rows.iter().find(|row| row[0]=="instance").unwrap();
            assert_eq!(instance[2]["_hidden_formula"],"Fixture!LenY=50.8");
            let placed = &view["instances"][instance[1].as_u64().unwrap() as usize];
            assert_eq!(view["definitions"][placed[1].as_u64().unwrap() as usize][0],"Nested");
            let second = rows.iter().find(|row| row[0]=="instance" && row[2]["_name"]=="Second").unwrap();
            assert_ne!(second[1],instance[1]);
            assert_eq!(second[2]["_hidden_formula"],"Fixture!LenY=25.4");
            if let Some(directory) = std::env::var_os("ARKITA_DYNAMIC_COMPONENT_FIXTURES") {
                let name = match format { ImportFormat::Stream(_) => "dynamic-2020.skp", ImportFormat::Zip => "dynamic-2026.skp" };
                std::fs::write(std::path::Path::new(&directory).join(name), &bytes).unwrap();
            }
        }
    }

    #[test]
    fn legacy_file_omits_image_definitions_and_preserves_later_mesh_owners() {
        let run = |def_index| GeometryRun { def_index, ..Default::default() };
        let mut model = Model::default();
        model.definitions = vec![
            Definition { kind: DefinitionKind::Image, ..Default::default() },
            Definition { name: "Component".into(), ..Default::default() },
        ];
        model.definition_links = vec![(10, 0), (20, 1)];
        model.geometry = vec![run(Some(10)), run(Some(20)), run(None)];
        model.geometry[2].topology.images_placed = 1;
        let format = ImportFormat::Stream(Release::R2020);
        let mut out = ViewWriter::new(Vec::new(), 4096);
        assert!(read_view(&mut out, &model, format, 4, true, 2048, texture_budget::MAX_IMAGE_BYTES).is_some());
        let view: serde_json::Value = serde_json::from_slice(&out.output).unwrap();
        assert_eq!(view["warnings"], serde_json::json!(["images"]));
        assert_eq!(view["definitions"], serde_json::json!([["Component", "", false]]));
        assert_eq!(view["meshes"].as_array().unwrap().len(), 2);
        assert_eq!(view["meshes"][0][0], 0);
        assert_eq!(view["meshes"][1][0], -1);
        assert_eq!(view["placementExport"], false);
        out = ViewWriter::new(Vec::new(), 4096);
        assert!(read_view(&mut out, &model, format, 4, false, 2048, texture_budget::MAX_IMAGE_BYTES).is_none());
    }
}

#[cfg(test)]
mod clipboard_tests {
    use super::{CLIPBOARD_TRANSFORM_TAG, ViewWriter, clipboard_stream_model};

    #[test]
    fn bounded_file_input_accepts_the_exact_limit_and_rejects_one_more_byte() {
        use std::io::{BufReader, Cursor};
        let input = |bytes| BufReader::with_capacity(3, Cursor::new(bytes));
        assert_eq!(super::read_file_source(input(b"12345678"), 8).unwrap().as_deref(), Some(&b"12345678"[..]));
        assert_eq!(super::read_file_source(input(b"12345678"), 7).unwrap(), None);
    }
    use std::io::Write;

    #[test]
    fn rejects_output_before_growing_the_buffer() {
        let mut output = ViewWriter::new(Vec::new(), 6);
        output.write_all(b"1234").unwrap();
        assert!(output.write_all(b"567").is_err());
        assert!(output.exceeded);
        assert_eq!(output.output, b"1234");
    }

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
