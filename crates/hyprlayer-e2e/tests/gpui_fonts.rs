//! Every type token resolves, through this OS's real GPUI text system, to the embedded face
//! `scripts/gpui-fonts.py` built for it, never a fallback. Needs `--features gpui`.

use std::sync::Arc;

use gpui::{
    font, px, App, Font, FontId, FontStyle, FontWeight, TestAppContext, TestDispatcher, TextSystem,
};
use gpui_component::Theme;
use hyprlayer_desktop::shell;
use hyprlayer_e2e::{json, Journey, Sandbox, Value};
use hyprlayer_ui::fonts;
use hyprlayer_ui::theme::{self, Mode, Tokens};
use hyprlayer_ui::type_scale::Type;

const MANIFEST: &str = include_str!("../../hyprlayer-ui/assets/fonts/manifest.json");

/// A face as the text system measures it, in font units.
fn fingerprint(ts: &TextSystem, id: FontId) -> Value {
    let upm = px(ts.units_per_em(id) as f32);
    let advance: serde_json::Map<String, Value> = "Hmo0"
        .chars()
        .map(|c| {
            let w = ts.advance(id, upm, c).map_or(-1.0, |s| f32::from(s.width));
            (c.to_string(), json!(w.round() as i64))
        })
        .collect();
    let o = ts.typographic_bounds(id, upm, 'o').map_or([-1, -1], |b| {
        [
            f32::from(b.size.width).round() as i64,
            f32::from(b.size.height).round() as i64,
        ]
    });
    json!({ "upm": ts.units_per_em(id), "advance": advance, "o_box": o })
}

/// Advances everywhere. The outline box too where the backend reports one: cosmic's
/// `typographic_bounds` is the advance by the line height, which can't tell JetBrains Mono's weights apart.
fn matches(got: &Value, face: &Value) -> bool {
    let outline = got["o_box"][0] != got["advance"]["o"];
    got["upm"] == face["upm"]
        && got["advance"] == face["advance"]
        && (!outline || got["o_box"] == face["o_box"])
}

fn resolve(ts: &TextSystem, family: &str, weight: FontWeight, italic: bool) -> (FontId, Value) {
    let f = Font {
        weight,
        style: if italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        },
        ..font(family.to_string())
    };
    let id = ts.resolve_font(&f);
    (id, fingerprint(ts, id))
}

#[test]
fn gpui_fonts() {
    let sandbox = Sandbox::new();
    let mut journey = Journey::new("gpui_fonts", &sandbox);
    let manifest: Vec<Value> = serde_json::from_str(MANIFEST).expect("parse the font manifest");
    #[cfg(target_os = "macos")]
    let platform: Arc<dyn gpui::PlatformTextSystem> = Arc::new(gpui_apple::AppleTextSystem::new());
    #[cfg(not(target_os = "macos"))]
    // Windows headless mode uses NoopTextSystem. The test context still owns the windowing.
    let platform = gpui_platform::current_platform(!cfg!(windows)).text_system();
    let cx = TestAppContext::build_with_text_system(TestDispatcher::new(0), None, platform);
    cx.update(|cx: &mut App| {
        shell::init(cx);
        theme::install(Mode::Dark, Tokens::dark(), cx);
    });
    let ts: Arc<TextSystem> = cx.update(|cx| cx.text_system().clone());
    let (fallback, fallback_print) =
        resolve(&ts, "Hyprlayer No Such Family", FontWeight::NORMAL, false);
    journey.note("fallback_face", fallback_print);

    journey.step("every embedded face registers and resolves to itself");
    let names = ts.all_font_names();
    for face in &manifest {
        let family = face["family"].as_str().expect("family");
        let weight = FontWeight(face["weight"].as_f64().expect("weight") as f32);
        let italic = face["italic"].as_bool().expect("italic");
        let (id, got) = resolve(&ts, family, weight, italic);
        let listed = names.iter().any(|n| n == family);
        journey.guard(
            &format!("{} resolves", face["file"].as_str().expect("file")),
            listed && id != fallback && matches(&got, face),
            json!({ "family": family, "weight": weight.0, "italic": italic, "listed": listed,
                    "fallback": id == fallback, "advance": got["advance"] }),
        );
    }

    journey.step("each type token resolves to its index.css face");
    for token in Type::ALL {
        let spec = token.spec();
        let (id, got) = resolve(&ts, spec.family, spec.weight, false);
        let face = manifest.iter().find(|f| {
            f["family"] == spec.family
                && f["weight"].as_f64() == Some(spec.weight.0 as f64)
                && f["italic"] == false
        });
        let resolved = face.is_some_and(|f| matches(&got, f));
        journey.guard(
            &format!("{token:?}"),
            resolved && id != fallback,
            json!({
                "family": spec.family,
                "weight": spec.weight.0,
                "size": spec.size,
                "line_height": (f64::from(spec.line_height) * 100.0).round() / 100.0,
                "face": face.map(|f| f["file"].clone()),
                "tracking": face.map(|f| f["tracking"].clone()),
                "fallback": id == fallback,
            }),
        );
    }

    journey.step(
        "italic prose and a recap's italic meta resolve to a slanted face, as WebKit slants them",
    );
    for family in [fonts::SANS, fonts::MONO] {
        let (upright, _) = resolve(&ts, family, FontWeight::NORMAL, false);
        let (italic, got) = resolve(&ts, family, FontWeight::NORMAL, true);
        let face = manifest
            .iter()
            .find(|f| f["family"] == family && f["weight"] == 400 && f["italic"] == true);
        journey.guard(
            &format!("{family} italic"),
            italic != upright && italic != fallback && face.is_some_and(|f| matches(&got, f)),
            json!({ "family": family, "slanted": italic != upright, "face": face.map(|f| f["file"].clone()) }),
        );
    }

    journey.step("untyped text and gpui-component chrome default to the embedded families");
    let (family, mono) = cx.update(|cx| {
        let t = Theme::global(cx);
        (t.font_family.to_string(), t.mono_font_family.to_string())
    });
    journey.guard(
        "the theme's sans and mono are the embedded Inter and JetBrains Mono",
        family == fonts::SANS && mono == fonts::MONO,
        json!({ "font_family": family, "mono_font_family": mono }),
    );
    let registered = |families: &[&str]| families.iter().all(|f| names.iter().any(|n| n == f));
    let sans: Vec<&str> = fonts::SANS_FAMILIES.iter().map(|f| f.family).collect();
    let mono: Vec<&str> = fonts::MONO_FAMILIES.iter().map(|f| f.family).collect();
    journey.guard(
        "the Interface and Code font pickers' families are registered",
        registered(&sans) && registered(&mono),
        json!({
            "interface": fonts::SANS_FAMILIES.iter().map(|f| f.label).collect::<Vec<_>>(),
            "code": fonts::MONO_FAMILIES.iter().map(|f| f.label).collect::<Vec<_>>(),
        }),
    );

    journey.step("each picked Interface and Code font resolves every token to its own face");
    for (s, sans) in fonts::SANS_FAMILIES.iter().enumerate() {
        for (m, mono) in fonts::MONO_FAMILIES.iter().enumerate() {
            fonts::pick(s, m);
            let resolved: Vec<Value> = Type::ALL
                .iter()
                .filter_map(|&token| {
                    let spec = token.spec();
                    let (id, got) = resolve(&ts, spec.family, spec.weight, false);
                    let face = manifest.iter().find(|f| {
                        f["family"] == spec.family
                            && f["weight"].as_f64() == Some(spec.weight.0 as f64)
                            && f["italic"] == false
                    });
                    let ok = id != fallback && face.is_some_and(|f| matches(&got, f));
                    (!ok).then(|| json!({ "token": format!("{token:?}"), "family": spec.family }))
                })
                .collect();
            journey.guard(
                &format!("{} with {}", sans.label, mono.label),
                resolved.is_empty(),
                json!({ "body": Type::Body.spec().family, "meta": Type::Meta.spec().family, "unresolved": resolved }),
            );
        }
    }
    fonts::pick(0, 0);

    journey.finish();
}
