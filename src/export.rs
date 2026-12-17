use std::collections::HashMap;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;
use skpwright::{
    Arc, ArchiveTarget, Curve, Definition, DefinitionKind, FaceTexture, GeometryRun, Guide,
    GuidePoint, INCH, Instance, Layer, Material, MeshEdge, MeshFace, Model, PlacedInstance,
    Release,
};

type Result<T> = std::result::Result<T, String>;

fn text(value: &Value) -> Result<&str> {
    value.as_str().ok_or_else(|| "Expected a string".into())
}

fn array(value: &Value) -> Result<&[Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| "Expected a list".into())
}

fn flag(value: &Value) -> bool {
    value.as_bool().unwrap_or(false)
}

fn number(value: &Value) -> Result<f64> {
    value
        .as_f64()
        .filter(|n| n.is_finite())
        .ok_or_else(|| "Expected a finite number".into())
}

fn vector<const N: usize>(value: &Value) -> Result<[f64; N]> {
    let values = array(value)?;
    if values.len() != N {
        return Err("Wrong coordinate count".into());
    }
    let mut result = [0.0; N];
    for (out, input) in result.iter_mut().zip(values) {
        *out = number(input)?;
    }
    Ok(result)
}

fn rgba(value: &Value) -> Result<[u8; 4]> {
    let mut result = [0; 4];
    for (out, input) in result.iter_mut().zip(vector::<4>(value)?) {
        if !(0.0..=255.0).contains(&input) || input.fract() != 0.0 {
            return Err("Invalid color channel".into());
        }
        *out = input as u8;
    }
    Ok(result)
}

fn lookup<T: Copy>(map: &HashMap<&str, T>, value: &Value) -> Result<T> {
    let id = text(value)?;
    map.get(id)
        .copied()
        .ok_or_else(|| format!("Unresolved record {}", id.chars().take(128).collect::<String>()))
}

fn optional<T: Copy>(map: &HashMap<&str, T>, value: &Value) -> Result<Option<T>> {
    if value.is_null() {
        Ok(None)
    } else {
        lookup(map, value).map(Some)
    }
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn unit(v: [f64; 3]) -> [f64; 3] {
    let length = v[0].hypot(v[1]).hypot(v[2]);
    v.map(|value| value / length)
}

struct TexturePlacement {
    width_m: f64,
    height_m: f64,
    rotation: f64,
}

const IDENTITY_TEXTURE: [f64; 9] = [1., 0., 0., 0., 1., 0., 0., 0., 1.];

impl TexturePlacement {
    fn new(texture: &Value) -> Result<Self> {
        let width_m = number(&texture["width"])?;
        let height_m = number(&texture["height"])?;
        if width_m <= 0. || height_m <= 0. {
            return Err("Invalid texture size".into());
        }
        let rotation = texture["rotationDegrees"]
            .as_f64()
            .unwrap_or_default()
            .to_radians();
        Ok(Self {
            width_m,
            height_m,
            rotation,
        })
    }

    fn on_face(
        &self,
        face_normal: [f64; 3],
        anchor: [f64; 3],
        origin: [f64; 3],
    ) -> ([f64; 9], Vec<[f64; 4]>) {
        // The Arkita renderer aligns a material consistently on parallel faces.
        let dominant = face_normal
            .iter()
            .copied()
            .reduce(|a, b| if b.abs() > a.abs() { b } else { a })
            .unwrap();
        let n = if dominant < 0. {
            face_normal.map(|x| -x)
        } else {
            face_normal
        };
        let u = if n[2].abs() > 0.75 {
            unit([1. - n[0] * n[0], -n[1] * n[0], -n[2] * n[0]])
        } else {
            unit(cross([0., 0., 1.], n))
        };
        let v = cross(u, n);
        let (sine, cosine) = self.rotation.sin_cos();
        let ark_u = std::array::from_fn(|i| u[i] * cosine + v[i] * sine);
        let ark_v = std::array::from_fn(|i| v[i] * cosine - u[i] * sine);
        let phase_anchor = std::array::from_fn(|i| anchor[i] + origin[i]);
        let offset_u = (dot(phase_anchor, ark_u) % self.width_m - dot(anchor, ark_u)) * INCH;
        let offset_v = (dot(phase_anchor, ark_v) % self.height_m - dot(anchor, ark_v)) * INCH;

        // SketchUp stores the inverse map, from texture inches to its face frame.
        let [nx, ny, nz] = face_normal;
        let skp_v = if nz.abs() > 1. - 1e-9 {
            [0., 1., 0.]
        } else {
            unit([-nz * nx, -nz * ny, 1. - nz * nz])
        };
        let skp_u = cross(skp_v, face_normal);
        let (a, b) = (dot(skp_u, ark_u), dot(skp_u, ark_v));
        let (c, d) = (dot(skp_v, ark_u), dot(skp_v, ark_v));
        let det = a * d - b * c;
        let map = [
            d / det,
            -b / det,
            0.,
            -c / det,
            a / det,
            0.,
            (offset_v * c - offset_u * d) / det,
            (offset_u * b - offset_v * a) / det,
            1.,
        ];
        let w = self.width_m * INCH;
        let h = self.height_m * INCH;
        let pins = [[0., 0.], [w, 0.], [w, h], [0., h]]
            .into_iter()
            .map(|[u, v]| {
                [
                    u,
                    v,
                    u * map[0] + v * map[3] + map[6],
                    u * map[1] + v * map[4] + map[7],
                ]
            })
            .collect();
        (map, pins)
    }
}

fn normal(vertices: &[[f64; 3]], ring: &[u32]) -> Result<[f64; 3]> {
    let coordinate = |i: u32| {
        vertices
            .get(i as usize)
            .copied()
            .ok_or("Missing face vertex")
    };
    let origin = coordinate(*ring.first().ok_or("Empty face")?)?;
    let from_origin = |point: [f64; 3]| std::array::from_fn(|i| point[i] - origin[i]);
    let mut sum = [0.0; 3];
    for edge in ring.windows(2) {
        let area = cross(
            from_origin(coordinate(edge[0])?),
            from_origin(coordinate(edge[1])?),
        );
        for i in 0..3 {
            sum[i] += area[i];
        }
    }
    let length = sum[0].hypot(sum[1]).hypot(sum[2]);
    if length <= 0.0 || !length.is_finite() {
        return Err("Invalid face normal".into());
    }
    Ok(sum.map(|value| value / length))
}

fn ring(
    loop_record: &Value,
    edges: &HashMap<&str, (usize, u32, u32)>,
    owner: usize,
) -> Result<Vec<u32>> {
    let mut vertices = Vec::new();
    let mut previous_end = None;
    for edge_use in array(&loop_record["edges"])? {
        let (edge_owner, mut start, mut end) = lookup(edges, &edge_use["edgeId"])?;
        if flag(&edge_use["reversed"]) {
            std::mem::swap(&mut start, &mut end);
        }
        if edge_owner != owner || previous_end.is_some_and(|previous| previous != start) {
            return Err("Disconnected face boundary".into());
        }
        vertices.push(start);
        previous_end = Some(end);
    }
    if vertices.len() < 3 || previous_end.as_ref() != vertices.first() {
        return Err("Unclosed face boundary".into());
    }
    Ok(vertices)
}

fn build_model(doc: &Value) -> Result<Model> {
    let mut model = Model::default();
    model.units.length_format = 0;
    model.units.length_unit = match text(&doc["header"]["displayUnit"])? {
        "inch" => 0,
        "foot" => 1,
        "millimetre" => 2,
        "centimetre" => 3,
        "metre" => 4,
        _ => return Err("Unknown drawing unit".into()),
    };

    let mut tags = HashMap::new();
    let default_tag = text(&doc["model"]["defaultTagId"])?;
    let entries = array(&doc["visibility"])?;
    let default = entries
        .iter()
        .find(|tag| tag["id"].as_str() == Some(default_tag))
        .ok_or("Missing default tag")?;
    for tag in std::iter::once(default).chain(
        entries
            .iter()
            .filter(|tag| tag["kind"] == "tag" && tag["id"].as_str() != Some(default_tag)),
    ) {
        let index = model.layers.len();
        let slot = u16::try_from(index).map_err(|_| "Too many tags")?;
        tags.insert(text(&tag["id"])?, slot);
        model.layer_links.push((slot, index));
        model.layers.push(Layer {
            name: if slot == 0 {
                "Layer0".into()
            } else {
                text(&tag["name"])?.into()
            },
            visible: flag(&tag["visible"]),
            rgba: rgba(&tag["colorRgba8"])?,
        });
    }
    model.active_layer = Some(usize::from(lookup(&tags, &doc["model"]["activeTagId"])?));

    let mut materials = HashMap::new();
    let mut textured_materials = HashMap::new();
    let mut images: HashMap<&str, (usize, std::sync::Arc<Vec<u8>>)> = HashMap::new();
    let mut image_bytes_remaining = skpwright::texture_budget::MAX_TOTAL_BYTES;
    let appearance = array(&doc["appearance"])?;
    let resources = appearance
        .iter()
        .map(|item| Ok((text(&item["id"])?, item)))
        .collect::<Result<HashMap<_, _>>>()?;
    for material in appearance.iter().filter(|item| item["kind"] == "material") {
        let id = text(&material["id"])?;
        let index = model.materials.len();
        let slot = u16::try_from(index + 1).map_err(|_| "Too many materials")?;
        model.material_links.push((slot, index));
        materials.insert(id, slot);
        let color = rgba(&material["colorRgba8"])?;
        let opacity = if flag(&material["useOpacity"]) {
            number(&material["opacity"])?
        } else {
            1.0
        };
        let name = text(&material["name"])?.into();
        let skp_material = if let Some(texture) = optional(&resources, &material["textureId"])? {
            let placement = TexturePlacement::new(texture)?;
            let image = lookup(&resources, &texture["imageId"])?;
            let resource_id = text(&image["resourceId"])?;
            let next_image = images.len();
            let (image_index, image_bytes) = match images.entry(resource_id) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.get().clone(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let resource = lookup(&resources, &image["resourceId"])?;
                    let encoded = text(&resource["storage"]["base64"])?;
                    let bytes = encoded.as_bytes();
                    if bytes.len() % 4 != 0 { return Err("Invalid texture encoding".into()); }
                    let padding = bytes.iter().rev().take(2).take_while(|&&byte| byte == b'=').count();
                    let length = bytes.len() / 4 * 3 - padding;
                    if length > skpwright::texture_budget::MAX_IMAGE_BYTES || length > image_bytes_remaining {
                        return Err("SketchUp images exceed the conversion budget".into());
                    }
                    let mut decoded = vec![0; length];
                    STANDARD.decode_slice(bytes, &mut decoded).map_err(|error| error.to_string())?;
                    image_bytes_remaining -= length;
                    entry.insert((next_image, std::sync::Arc::new(decoded))).clone()
                }
            };
            let extension = if image_bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                "png"
            } else if image_bytes.starts_with(b"\xff\xd8\xff") {
                "jpg"
            } else {
                return Err("Only embedded PNG and JPEG textures can be exported".into());
            };
            let applied_size_in = Some((placement.width_m * INCH, placement.height_m * INCH));
            textured_materials.insert(slot, placement);
            Material::Textured {
                name,
                texture: Some(format!("arkita-texture-{image_index}.{extension}")),
                applied_size_in,
                jpeg_quality: None,
                image_bytes: Some(image_bytes),
                avg_rgba: Some([255; 4]),
                colorized: false,
                texture_avg_rgba: Some([255; 4]),
                colorize_type: 0,
                opacity,
            }
        } else {
            Material::Solid {
                name,
                rgba: [color[0], color[1], color[2], 255],
                opacity,
                colorize_type: 0,
            }
        };
        model.materials.push(skp_material);
    }
    let material = |value: &Value| optional(&materials, value);
    let tag = |value: &Value| optional(&tags, value).map(Option::unwrap_or_default);

    let hierarchy = array(&doc["hierarchy"])?;
    let mut definitions = HashMap::new();
    let mut owners = HashMap::new();
    let mut texture_origins = vec![[0.0; 3]];
    model.geometry.push(GeometryRun::default());
    let root = text(&doc["model"]["rootDefinitionId"])?;
    for definition in hierarchy.iter().filter(|item| item["kind"] == "definition") {
        let id = text(&definition["id"])?;
        let collection = text(&definition["ownedCollectionId"])?;
        if id == root {
            owners.insert(collection, 0);
            continue;
        }
        let kind = match text(&definition["definitionKind"])? {
            "group" => DefinitionKind::Group,
            "component" => DefinitionKind::Component,
            _ => return Err("Invalid component definition".into()),
        };
        let index = model.definitions.len();
        let key = u32::try_from(index + 1).map_err(|_| "Too many component definitions")?;
        let behaviour = &definition["behavior"];
        let snap_plane = text(&behaviour["snapTo"])?;
        model.definitions.push(Definition {
            name: text(&definition["name"])?.into(),
            kind,
            description: text(&definition["description"])?.into(),
            map_index: Some(key as usize),
            behaviour: skpwright::Behaviour {
                glues_to_surface: snap_plane != "none",
                glue_plane: match snap_plane {
                    "horizontal" => 1,
                    "vertical" => 2,
                    "sloped" => 3,
                    _ => 0,
                },
                cuts_opening: flag(&behaviour["cutsOpening"]),
                always_faces_camera: flag(&behaviour["alwaysFaceCamera"]),
                ..Default::default()
            },
            ..Default::default()
        });
        model.definition_links.push((key, index));
        definitions.insert(id, key);
        owners.insert(collection, model.geometry.len());
        model.geometry.push(GeometryRun {
            def_index: Some(key as usize),
            ..Default::default()
        });
        let origin = &definition["textureOrigin"];
        texture_origins.push(if origin.is_null() {
            [0.; 3]
        } else {
            vector(origin)?
        });
    }

    let records = array(&doc["geometry"])?;
    let mut vertices = HashMap::new();
    let mut curves = HashMap::new();
    let mut edges = HashMap::new();
    let mut loops = HashMap::new();
    let mut pid = 0u32;
    for record in records {
        let owner = lookup(&owners, &record["collectionId"])?;
        let run = &mut model.geometry[owner];
        let id = text(&record["id"])?;
        match text(&record["kind"])? {
            "vertex" => {
                let index =
                    u32::try_from(run.mesh.vertices.len()).map_err(|_| "Too many vertices")?;
                vertices.insert(id, (owner, index));
                run.mesh.vertices.push(vector(&record["position"])?);
            }
            "curve" => {
                let index = u32::try_from(run.curves.len()).map_err(|_| "Too many curves")?;
                curves.insert(id, (owner, index));
                let parameters = &record["parameters"];
                let arc = if parameters.is_null() {
                    None
                } else {
                    let radius = number(&parameters["radius"])?;
                    let axis = vector::<3>(&parameters["xAxis"])?;
                    let normal = vector(&parameters["normal"])?;
                    let start = number(&parameters["startAngle"])?;
                    Some(Arc {
                        center_m: vector(&parameters["center"])?,
                        normal,
                        x_axis_m: axis.map(|v| v * radius),
                        y_axis_m: cross(normal, axis).map(|v| v * radius),
                        radius_m: radius,
                        start_rad: start,
                        end_rad: start + number(&parameters["sweepAngle"])?,
                    })
                };
                pid += 1;
                let members = u32::try_from(array(&record["edgeIds"])?.len())
                    .map_err(|_| "Too many curve edges")?;
                run.curves.push(Curve { pid, members, arc });
            }
            "loop" => {
                loops.insert(id, record);
            }
            "edge" | "face" | "guideLine" | "guidePoint" => {}
            _ => return Err("Unknown geometry record".into()),
        }
    }

    for record in records.iter().filter(|record| record["kind"] == "edge") {
        let owner = lookup(&owners, &record["collectionId"])?;
        let (start_owner, start) = lookup(&vertices, &record["startVertexId"])?;
        let (end_owner, end) = lookup(&vertices, &record["endVertexId"])?;
        let curve = optional(&curves, &record["curveId"])?;
        if start_owner != owner
            || end_owner != owner
            || curve.is_some_and(|(curve_owner, _)| curve_owner != owner)
        {
            return Err("Invalid edge owner".into());
        }
        edges.insert(text(&record["id"])?, (owner, start, end));
        pid += 1;
        model.geometry[owner].mesh.edges.push(MeshEdge {
            pid,
            v0: start,
            v1: end,
            soft: flag(&record["soft"]),
            smooth: flag(&record["smooth"]),
            hidden: flag(&record["hidden"]),
            casts_shadows: flag(&record["castsShadows"]),
            receives_shadows: flag(&record["receivesShadows"]),
            layer: tag(&record["tagId"])?,
            material: material(&record["materialId"])?,
            curve: curve.map(|(_, index)| index),
        });
    }

    for record in records {
        let kind = text(&record["kind"])?;
        if !matches!(kind, "face" | "guideLine" | "guidePoint") {
            continue;
        }
        let owner = lookup(&owners, &record["collectionId"])?;
        let run = &mut model.geometry[owner];
        let hidden = flag(&record["hidden"]);
        let casts_shadows = flag(&record["castsShadows"]);
        let receives_shadows = flag(&record["receivesShadows"]);
        let layer = tag(&record["tagId"])?;
        pid += 1;
        match kind {
            "face" => {
                let outer = ring(lookup(&loops, &record["outerLoopId"])?, &edges, owner)?;
                let holes = array(&record["innerLoopIds"])?
                    .iter()
                    .map(|id| ring(lookup(&loops, id)?, &edges, owner))
                    .collect::<Result<_>>()?;
                let normal = normal(&run.mesh.vertices, &outer)?;
                if !record["frontUvMappingId"].is_null() || !record["backUvMappingId"].is_null() {
                    return Err("Custom imported texture coordinates cannot be exported yet".into());
                }
                let front_material = material(&record["frontMaterialId"])?;
                let back_material = material(&record["backMaterialId"])?;
                let front = front_material.and_then(|slot| textured_materials.get(&slot));
                let back = back_material.and_then(|slot| textured_materials.get(&slot));
                let convert = |placement: Option<&TexturePlacement>| {
                    placement.map_or((IDENTITY_TEXTURE, Vec::new()), |info| {
                        info.on_face(
                            normal,
                            run.mesh.vertices[outer[0] as usize],
                            texture_origins[owner],
                        )
                    })
                };
                let texture = if front.is_some() || back.is_some() {
                    let (front, front_pins) = convert(front);
                    let (back, back_pins) = convert(back);
                    Some(Box::new(FaceTexture {
                        front,
                        back,
                        front_extra: [0.; 3],
                        back_extra: [0.; 3],
                        front_pins,
                        back_pins,
                        flags: [1, 0],
                    }))
                } else {
                    None
                };
                run.mesh.faces.push(MeshFace {
                    pid,
                    outer,
                    holes,
                    normal,
                    hidden,
                    casts_shadows,
                    receives_shadows,
                    layer,
                    front_material,
                    back_material,
                    texture,
                });
            }
            "guidePoint" => {
                let point_m = vector(&record["position"])?;
                let anchor_m = if record["anchor"].is_null() {
                    point_m
                } else {
                    vector(&record["anchor"])?
                };
                run.guide_points.push(GuidePoint {
                    pid,
                    point_m,
                    anchor_m,
                    hidden,
                    casts_shadows,
                    receives_shadows,
                    layer,
                    material: material(&record["materialId"])?,
                    flag: record["originFlag"].as_u64().unwrap_or(1) as u8,
                });
            }
            _ => {
                model.guides.push(Guide {
                    pid,
                    def_index: run.def_index,
                    point_m: vector(&record["position"])?,
                    direction: vector(&record["direction"])?,
                    hidden,
                    casts_shadows,
                    receives_shadows,
                    layer,
                    material: material(&record["materialId"])?,
                    bounds: [-1e30, 1e30],
                    stipple: 0xffff,
                });
            }
        }
    }

    for instance in hierarchy {
        let group = match text(&instance["kind"])? {
            "group" => true,
            "componentInstance" => false,
            "definition" => continue,
            _ => return Err("Placed images cannot be exported yet".into()),
        };
        let owner = lookup(&owners, &instance["collectionId"])?;
        let defref = lookup(&definitions, &instance["definitionId"])?;
        let matrix = vector::<16>(&instance["transform"])?;
        let translation_m = [matrix[12], matrix[13], matrix[14]];
        let [x, y, z] = translation_m.map(|n| n * INCH);
        let transform = [
            matrix[0], matrix[4], matrix[8], matrix[1], matrix[5], matrix[9], matrix[2], matrix[6],
            matrix[10], x, y, z, 1.0,
        ];
        let layer = tag(&instance["tagId"])?;
        let material = material(&instance["materialId"])?;
        if material.is_some_and(|slot| textured_materials.contains_key(&slot)) {
            return Err(
                "Apply textures to faces, rather than to an entire group or component".into(),
            );
        }
        let hidden = flag(&instance["hidden"]) || flag(&instance["dynamicHidden"]);
        let casts_shadows = flag(&instance["castsShadows"]);
        let receives_shadows = flag(&instance["receivesShadows"]);
        pid += 1;
        model.geometry[owner].placed.push(PlacedInstance {
            pid,
            defref,
            transform,
            is_group: group,
            material: material.unwrap_or(0),
            hidden,
            layer,
            slot: None,
            guid: String::new(),
            casts_shadows,
            receives_shadows,
            locked: flag(&instance["locked"]),
        });
        model.instances.push(Instance {
            pid,
            defref,
            definition: None,
            offset: 0,
            transform,
            translation_m,
            material,
            name: Some(text(&instance["name"])?.into()),
            is_group: Some(group),
            hidden: Some(hidden),
            layer: Some(layer),
            slot: None,
            guid: String::new(),
            casts_shadows: Some(casts_shadows),
            receives_shadows: Some(receives_shadows),
            locked: Some(flag(&instance["locked"])),
        });
    }
    Ok(model)
}

pub fn write_model(json: &[u8], version: &str, output_limit: usize) -> Result<Vec<u8>> {
    let document = serde_json::from_slice(json).map_err(|error| error.to_string())?;
    let model = build_model(&document)?;
    let (bytes, notes) = skpwright::output_budget::limited(output_limit, || match version {
        "2017" => model.to_release(Release::R2017),
        "2019" => model.to_release(Release::R2019),
        "2020" => model.to_release(Release::R2020),
        "modern" => model.to_archive(ArchiveTarget::ByContent),
        _ => Err(skpwright::Error("Unknown SKP export version".into())),
    }).map_err(|error| error.to_string())?;
    if !notes.is_empty() {
        return Err(notes.join("; "));
    }
    skpwright::verify(&bytes).map_err(|error| error.to_string())?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exports_texture_bytes_and_rotated_mapping_in_each_target() {
        let png = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAFklEQVR4nGP4z8DwHwyBdMP/////AwBHTQl4+DV+LgAAAABJRU5ErkJggg==";
        let document = json!({
            "header": {"displayUnit":"metre"},
            "model": {"rootDefinitionId":"root","defaultTagId":"default","activeTagId":"default"},
            "visibility": [{"id":"default","kind":"tag","visible":true,"colorRgba8":[255,255,255,255]}],
            "appearance": [
                {"id":"image-data","kind":"resource","storage":{"base64":png}},
                {"id":"image","kind":"imageAsset","resourceId":"image-data"},
                {"id":"tile","kind":"texture","imageId":"image","width":2,"height":3,"rotationDegrees":30},
                {"id":"paint","kind":"material","name":"Checker","textureId":"tile","colorRgba8":[255,255,255,255],
                    "useOpacity":true,"opacity":0.65},
                {"id":"paint-second","kind":"material","name":"Checker second","textureId":"tile","colorRgba8":[255,255,255,255]}
            ],
            "hierarchy": [{"id":"root","kind":"definition","ownedCollectionId":"drawing"}],
            "geometry": [
                {"id":"v1","kind":"vertex","collectionId":"drawing","position":[0,0,0]},
                {"id":"v2","kind":"vertex","collectionId":"drawing","position":[2,0,0]},
                {"id":"v3","kind":"vertex","collectionId":"drawing","position":[0,1,0]},
                {"id":"a","kind":"edge","collectionId":"drawing","startVertexId":"v1","endVertexId":"v2"},
                {"id":"b","kind":"edge","collectionId":"drawing","startVertexId":"v2","endVertexId":"v3"},
                {"id":"c","kind":"edge","collectionId":"drawing","startVertexId":"v3","endVertexId":"v1"},
                {"id":"loop","kind":"loop","collectionId":"drawing","edges":[{"edgeId":"a"},{"edgeId":"b"},{"edgeId":"c"}]},
                {"id":"face","kind":"face","collectionId":"drawing","outerLoopId":"loop","innerLoopIds":[],"frontMaterialId":"paint"}
            ]
        });
        for version in ["2017", "2019", "2020", "modern"] {
            let input = serde_json::to_vec(&document).unwrap();
            let bytes = write_model(&input, version, crate::LIMIT as usize).unwrap();
            let error = write_model(&input, version, 64).unwrap_err();
            assert!(error.contains(skpwright::output_budget::LIMIT_MESSAGE), "{version}: {error}");
            if version == "modern" {
                crate::zip_budget::check(&bytes, crate::memory_budget::ImportBudget::from_available(8 * 1024 * 1024 * 1024)).unwrap();
            }
            let mut decoded = skpwright::texture_budget::limited(|| Model::parse(&bytes)).unwrap().unwrap();
            let images = decoded.materials.iter().filter_map(|material| match material {
                Material::Textured { image_bytes, .. } => image_bytes.as_ref(),
                _ => None,
            }).collect::<Vec<_>>();
            assert_eq!(images.len(), 2, "{version}");
            assert!(std::sync::Arc::ptr_eq(images[0], images[1]), "{version} duplicated a shared texture");
            let face = &decoded
                .geometry
                .iter()
                .find(|run| run.def_index.is_none())
                .unwrap()
                .mesh
                .faces[0];
            let Material::Textured {
                image_bytes,
                applied_size_in,
                opacity,
                ..
            } = decoded.material_of(face.front_material.unwrap()).unwrap()
            else {
                panic!("Lost face texture in {version}")
            };
            assert_eq!(
                image_bytes.as_deref().unwrap(),
                &STANDARD.decode(png).unwrap(),
                "{version}"
            );
            assert!(
                (opacity - 0.65).abs() < 1e-5,
                "{version} opacity: {opacity}"
            );
            let mapping = face
                .uv_xform(skpwright::Side::Front, applied_size_in.unwrap())
                .unwrap();
            let [u, v] = mapping.apply([2., 0., 0.]);
            assert!(
                (u - 3.0f64.sqrt() / 2.).abs() < 1e-8,
                "{version} U: {u}, size: {applied_size_in:?}, mapping: {:?}",
                face.texture
            );
            assert!((v + 1. / 3.).abs() < 1e-8, "{version} V: {v}");
            if version == "2020" {
                let format = crate::ImportFormat::Stream(skpwright::Release::R2020);
                let mut response = crate::ViewWriter::new(Vec::new(), crate::LIMIT as usize);
                skpwright::StreamDocument::verify_bytes(&bytes).unwrap();
                let mut damaged = bytes.clone();
                damaged.pop();
                assert!(skpwright::StreamDocument::verify_bytes(&damaged).is_err());
                let mut file_model = decoded.clone();
                let root = file_model.geometry.iter_mut().find(|run| run.def_index.is_none()).unwrap();
                root.relationships.push([1, 2]);
                let mut oversized = root.mesh.faces[0].clone();
                oversized.outer.resize(2049, 0);
                root.mesh.faces.push(oversized);
                crate::read_view(&mut response, &file_model, format, 4, true, 2048, skpwright::texture_budget::MAX_IMAGE_BYTES).unwrap();
                let view: Value = serde_json::from_slice(&response.output).unwrap();
                let warnings = view["warnings"].as_array().unwrap();
                for warning in ["metadata", "textures", "faces"] {
                    assert!(warnings.iter().any(|entry| entry == warning));
                }
                assert_eq!(view["placementExport"], false);
                assert_eq!(view["meshes"][0][3].as_array().unwrap().len(), 1);
                let face = &view["meshes"][0][3][0];
                let material = &view["materials"][face[1].as_u64().unwrap() as usize];
                assert_eq!(material.as_array().unwrap().len(), 3);
                assert_eq!(face.as_array().unwrap().len(), 8);
                response = crate::ViewWriter::new(Vec::new(), crate::LIMIT as usize);
                assert!(crate::read_view(&mut response, &decoded, format, 2, false, 2048, skpwright::texture_budget::MAX_IMAGE_BYTES).is_none());
                response = crate::ViewWriter::new(Vec::new(), crate::LIMIT as usize);
                crate::read_view(&mut response, &decoded, format, 3, false, 2048, skpwright::texture_budget::MAX_IMAGE_BYTES).unwrap();
                let view: Value = serde_json::from_slice(&response.output).unwrap();
                assert_eq!(view["format"], "archita-skp-view-v3");
                let face = &view["meshes"][0][3][0];
                let material = &view["materials"][face[1].as_u64().unwrap() as usize];
                assert_eq!(material[3]["mediaType"], "image/png");
                assert_eq!(material[3]["image"], png);
                assert!(face[8][1].is_null());
                let coordinates = face[8][0].as_array().unwrap();
                assert_eq!(coordinates.len(), 3);
                assert!(coordinates.iter().any(|pair| {
                    (pair[0].as_f64().unwrap() - u).abs() < 1e-8 &&
                        (pair[1].as_f64().unwrap() - v).abs() < 1e-8
                }));

                let texture = &mut decoded.geometry.iter_mut()
                    .find(|run| run.def_index.is_none()).unwrap().mesh.faces[0].texture;
                texture.as_mut().unwrap().front[2] = 1e-17;
                response = crate::ViewWriter::new(Vec::new(), crate::LIMIT as usize);
                crate::read_view(&mut response, &decoded, format, 4, false, 2048, skpwright::texture_budget::MAX_IMAGE_BYTES).unwrap();
                let view: Value = serde_json::from_slice(&response.output).unwrap();
                assert_eq!(view["format"], "archita-skp-view-v4");
                assert!(view["meshes"][0][3][0][8][0].as_array().unwrap().iter().any(|pair| {
                    (pair[0].as_f64().unwrap() - u).abs() < 1e-8 &&
                        (pair[1].as_f64().unwrap() - v).abs() < 1e-8
                }));

                decoded.geometry.iter_mut().find(|run| run.def_index.is_none()).unwrap()
                    .mesh.faces[0].texture.as_mut().unwrap().front[2] = 1e-4;
                response = crate::ViewWriter::new(Vec::new(), crate::LIMIT as usize);
                assert!(crate::read_view(&mut response, &decoded, format, 4, false, 2048, skpwright::texture_budget::MAX_IMAGE_BYTES).is_none());
            }
        }
    }
}
