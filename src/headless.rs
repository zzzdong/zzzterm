//! Headless verification helpers: CPU software PNG capture of a Rune `Runtime` and
//! element-tree summaries (no window, GPU, or `.await` required).

use std::path::Path;

use rune::Runtime;
use rune::render::cpu_boot;

/// Renders the runtime's current frame into an RGBA PNG using Rune's CPU rasterizer.
/// `cpu_boot::Target` writes BGRA bytes, so we swap R/B before encoding.
pub fn render_cpu_png<S: 'static>(
    rt: &mut Runtime<S>,
    size: (u32, u32),
    path: impl AsRef<Path>,
) -> Result<(), String> {
    let (w, h) = size;
    let len = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| format!("render size overflow: {w}x{h}"))?;
    let mut px = vec![0u8; len];
    {
        let clear = rt.clear_color();
        let bufs = rt.paint_buffers_mut();
        let scene = cpu_boot::Scene::new(bufs.instances, bufs.atlas, bufs.images, (w, h), clear)
            .degraded(true);
        cpu_boot::paint(&scene, &mut cpu_boot::Target::new(&mut px, w, h), 4)
            .map_err(|e| format!("cpu_boot refused frame (needs GPU): {e:?}"))?;
    }
    for px4 in px.as_chunks_mut::<4>().0 {
        px4.swap(0, 2);
    }

    let file = std::fs::File::create(path.as_ref()).map_err(|e| e.to_string())?;
    let mut encoder = png::Encoder::new(file, w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(&px).map_err(|e| e.to_string())?;
    Ok(())
}

/// Formats the presented element tree as indented lines for inspection.
pub fn element_tree_lines<S: 'static>(rt: &Runtime<S>) -> Vec<String> {
    rt.elements()
        .into_iter()
        .map(|e| {
            format!(
                "key={:?} role={} rect={:.0},{:.0},{:.0},{:.0} text={:?}",
                e.key, e.role, e.rect[0], e.rect[1], e.rect[2], e.rect[3], e.text
            )
        })
        .collect()
}
