use anyhow::{Result, bail};

// WHY: the theme uses items of the shared file that this check does not.
#[allow(dead_code)]
#[path = "../../crates/hyprlayer-ui/src/ground.rs"]
mod ground;

use ground::{MIN_RATIO, PAIRS, Paint, Shade, Shades, THEMES};

type Rgb = [f32; 3];

fn rgb(hex: u32) -> Rgb {
    [16, 8, 0].map(|shift| ((hex >> shift) & 0xff) as f32 / 255.0)
}

fn composite(top: Rgb, alpha: f32, under: Rgb) -> Rgb {
    [0, 1, 2].map(|i| top[i] * alpha + under[i] * (1.0 - alpha))
}

fn paint(p: Paint, under: Rgb, shades: &Shades) -> Rgb {
    composite(rgb(shades.of(p.shade)), p.alpha, under)
}

fn luminance(c: Rgb) -> f32 {
    let linear = |v: f32| match v <= 0.04045 {
        true => v / 12.92,
        false => ((v + 0.055) / 1.055).powf(2.4),
    };
    0.2126 * linear(c[0]) + 0.7152 * linear(c[1]) + 0.0722 * linear(c[2])
}

fn ratio(a: Rgb, b: Rgb) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

pub fn check() -> Result<()> {
    let measured: Vec<(&str, &str, f32)> = THEMES
        .iter()
        .flat_map(|(theme, shades)| {
            let window = rgb(shades.of(Shade::Surface));
            PAIRS.iter().map(move |pair| {
                let ground = paint(pair.ground, window, shades);
                let fill = paint(pair.fill, ground, shades);
                (*theme, pair.control, ratio(fill, ground))
            })
        })
        .collect();
    let faint: Vec<String> = measured
        .iter()
        .filter(|(_, _, r)| *r < MIN_RATIO)
        .map(|(theme, control, r)| format!("{theme}: {control} is {r:.3}:1"))
        .collect();
    if !faint.is_empty() {
        bail!(
            "a fill nearly vanishes on its ground (below {MIN_RATIO}:1, crates/hyprlayer-ui/src/ground.rs). \
             Give the control the fill of the ground it sits on (Tokens::fill), or change the token:\n  {}",
            faint.join("\n  ")
        );
    }
    let lowest = measured
        .iter()
        .map(|(_, _, r)| *r)
        .fold(f32::INFINITY, f32::min);
    println!(
        "contrast: {} fill pairs across {} themes, lowest {lowest:.3}:1 (min {MIN_RATIO}:1)",
        PAIRS.len(),
        THEMES.len()
    );
    Ok(())
}
