use crate::{GlobalState, Renderer, convert_blend_mode, derive_settings};
use hayro_interpret::{BlendMode, CacheKey, MaskType, SoftMask};
use kurbo::Rect;
use vello_cpu::color::palette::css::BLACK;
use vello_cpu::color::{AlphaColor, Srgb};
use vello_cpu::{Mask, Pixmap, RenderSettings};

impl Renderer<'_> {
    pub(super) fn apply_soft_mask(&mut self, mask: Option<&SoftMask<'_>>) {
        if let Some(mask) = mask {
            let mask = self.soft_mask(mask);
            self.ctx.set_mask(mask);
        } else {
            self.ctx.reset_mask();
        }
    }

    pub(super) fn push_transparency_group(
        &mut self,
        opacity: f32,
        mask: Option<SoftMask<'_>>,
        blend_mode: BlendMode,
    ) {
        let mask = mask.map(|m| self.soft_mask(&m));
        self.ctx.push_layer(
            None,
            Some(convert_blend_mode(blend_mode)),
            Some(opacity),
            mask,
            None,
        );
    }

    fn soft_mask(&mut self, mask: &SoftMask<'_>) -> Mask {
        let key = mask.cache_key();
        if let Some(mask) = self.soft_mask_cache.get(&key) {
            return mask.clone();
        }
        let (width, height) = (self.ctx.width(), self.ctx.height());
        let settings = *self.ctx.render_settings();
        let drawn = draw_soft_mask(mask, settings, width, height, self.global).unwrap_or_else(|| {
            self.empty_mask
                .get_or_insert_with(|| {
                    let size = usize::from(width) * usize::from(height);
                    Mask::from_parts(vec![0; size], width, height)
                })
                .clone()
        });
        self.soft_mask_cache.insert(key, drawn.clone());
        drawn
    }

    pub(super) fn pop_transparency_group(&mut self) {
        self.ctx.pop_layer();
    }
}

/// Nothing means that the mask hides the whole page.
fn draw_soft_mask(
    mask: &SoftMask<'_>,
    settings: RenderSettings,
    width: u16,
    height: u16,
    global: &GlobalState,
) -> Option<Mask> {
    let bg_color = mask.background_color().to_rgba();
    let apply_bg = bg_color.to_rgba8() != BLACK.to_rgba8().to_u8_array();
    let page = Rect::new(0.0, 0.0, f64::from(width), f64::from(height));
    // Most masks are much smaller than the page, and there is nothing to draw
    // outside of them. The background, if there is one, is everywhere.
    let area = if apply_bg {
        page
    } else {
        mask.area().inflate(1.0, 1.0).expand().intersect(page)
    };
    let mut nothing = [0];
    if let Some(transfer_function) = mask.transfer_function() {
        transfer_function.apply_to(&mut nothing);
    }
    let [nothing] = nothing;
    let is_empty = !(area.width() >= 1.0 && area.height() >= 1.0);
    if is_empty {
        let size = usize::from(width) * usize::from(height);
        return (nothing != 0).then(|| Mask::from_parts(vec![nothing; size], width, height));
    }

    let (area_width, area_height) = (area.width() as u16, area.height() as u16);
    let mut ctx =
        vello_cpu::RenderContext::new_with(area_width, area_height, derive_settings(&settings));
    ctx.set_aliasing_threshold(global.aliasing_threshold);
    let mut renderer = Renderer::new(&mut ctx, global);

    if apply_bg {
        renderer
            .ctx
            .set_paint(AlphaColor::<Srgb>::new(bg_color.components()));
        renderer.ctx.fill_rect(&page);
        renderer.ctx.push_layer(None, None, None, None, None);
    }

    mask.interpret_moved(&mut renderer, area.origin().to_vec2());

    if apply_bg {
        renderer.ctx.pop_layer();
    }

    let mut pix = Pixmap::new(area_width, area_height);
    renderer.ctx.flush();
    let mut resources = vello_cpu::Resources::default();
    renderer.ctx.render(&mut pix, &mut resources);

    let mut drawn: Vec<u8> = match mask.mask_type() {
        MaskType::Luminosity => pix
            .data()
            .iter()
            .map(|p| {
                // The parts of the colours in 1/65536; their sum is exactly 1.
                let light = u32::from(p.r) * 13933 + u32::from(p.g) * 46871 + u32::from(p.b) * 4732;
                ((light + 32768) >> 16) as u8
            })
            .collect(),
        MaskType::Alpha => pix.data().iter().map(|p| p.a).collect(),
    };
    if let Some(transfer_function) = mask.transfer_function() {
        transfer_function.apply_to(&mut drawn);
    }
    if (area_width, area_height) == (width, height) {
        return Some(Mask::from_parts(drawn, width, height));
    }

    let row = usize::from(width);
    let mut whole = vec![nothing; row * usize::from(height)];
    let rows = whole.chunks_exact_mut(row).skip(area.y0 as usize);
    for (row, drawn) in rows.zip(drawn.chunks_exact(usize::from(area_width))) {
        row[area.x0 as usize..][..usize::from(area_width)].copy_from_slice(drawn);
    }
    Some(Mask::from_parts(whole, width, height))
}
