// SPDX-License-Identifier: MPL-2.0

use std::borrow::Cow;

use art3m1s_render::host::{FramePixels, FrameTexture};
use art3m1s_render::{Extent2D, TextureId};
use art3m1s_rnscripter::{
    FrameAssets, GlyphTexture, ImageSource, project_frame, project_interactive_frame,
};
use rnscripter::{
    DialogueGlyph, ImageTransparency, Program, SceneFilter, TextDirection, Vm, Yield,
};

struct SyntheticAssets;

impl FrameAssets for SyntheticAssets {
    fn image(&self, source: ImageSource<'_>) -> Option<FrameTexture<'_>> {
        let ImageSource::Raster(spec) = source else {
            return None;
        };
        let id = match spec.path {
            "background.bmp" => 1,
            "back.bmp" => 2,
            "portrait.bmp" => 3,
            "front.bmp" => {
                assert_eq!(spec.transparency, ImageTransparency::Alpha);
                assert_eq!(spec.cells, 2);
                4
            }
            "extended.bmp" => 5,
            _ => return None,
        };
        Some(texture(id))
    }

    fn glyph(
        &self,
        glyph: DialogueGlyph<'_>,
        _direction: TextDirection,
        _bold: bool,
    ) -> Option<GlyphTexture<'_>> {
        (glyph.character == 'A').then(|| GlyphTexture {
            texture: texture(6),
            offset: [2, 3],
        })
    }
}

fn texture(id: u64) -> FrameTexture<'static> {
    FrameTexture {
        id: TextureId(id),
        revision: Some(1),
        extent: Extent2D::new(8, 4),
        pixels: FramePixels::Rgba8(Cow::Borrowed(&[255; 8 * 4 * 4])),
    }
}

#[test]
fn projects_published_layers_and_dialogue_in_script_order() {
    let source = r#"*start
bg "background.bmp",1
humanz 5
lsp 9,"back.bmp",0,0
underline 100
ld l,"portrait.bmp",1
lsp 2,":a/2;front.bmp",4,5,128
cell 2,1
lsp2 1,"extended.bmp",40,60,100,100,0
print 1
setwindow 10,20,4,2,16,16,0,0,0,0,0,#ffffff,0,0,319,239
`A@
end
"#;
    let program = Program::parse(source).unwrap();
    let mut vm = Vm::from_owned(program);
    assert_eq!(vm.run(0, None, 100).unwrap(), Yield::Advance);
    let size = Extent2D::new(320, 240);
    let mut scene = vm.scene().clone();
    let frame = project_frame(&scene, size, &SyntheticAssets).unwrap();
    let ids = |commands: &[art3m1s_render::DrawCommand]| {
        commands
            .iter()
            .map(|command| command.texture.0)
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&frame.draw.commands), [1, 2, 3, 4, 5, 6]);
    let [background, _, portrait, front, extended, glyph] = &frame.draw.commands[..] else {
        unreachable!();
    };
    assert_eq!(background.transform.translation.to_array(), [156., 118.]);
    assert_eq!(portrait.transform.translation.to_array(), [76., 96.]);
    assert_eq!(front.clip.uv_offset, [0.5, 0.]);
    assert_eq!(front.clip.quad_size, [4., 4.]);
    assert_eq!(front.opacity, 128. / 255.);
    assert_eq!(extended.transform.translation.to_array(), [36., 58.]);
    assert_eq!(glyph.transform.translation.to_array(), [12., 23.]);

    scene.filter = SceneFilter {
        monochrome: Some([255, 128, 0]),
        ..Default::default()
    };
    let projected = project_interactive_frame(&scene, size, &SyntheticAssets, &[], None).unwrap();
    let filter = projected.filter.unwrap();
    assert_eq!(filter.filter, scene.filter);
    assert_eq!(filter.prefix_len, 5);

    scene.window_behind_sprites = true;
    let projected = project_interactive_frame(&scene, size, &SyntheticAssets, &[], None).unwrap();
    assert_eq!(ids(&projected.frame.draw.commands), [1, 2, 3, 5, 6, 4]);
    assert_eq!(projected.filter.unwrap().prefix_len, 3);
}

#[test]
fn translated_standard_choice_uses_the_rendered_label_width_and_original_index() {
    use rnscripter::Input;

    let program = Program::parse(
        r#"*start
selectcolor #ff0000,#00ff00
select "A",*first,"B",*second
*first
mov %1,1
end
*second
mov %1,2
end
"#,
    )
    .unwrap();
    let mut vm = Vm::new(&program);
    let Yield::Choice(options) = vm.run(0, None, 100).unwrap() else {
        panic!("expected a standard choice");
    };
    let source = options.to_vec();
    vm.set_text_translator(|text| (text == "A").then(|| "AAAA".to_owned()));
    let Yield::Choice(options) = vm.run(0, None, 100).unwrap() else {
        panic!("expected a translated choice");
    };
    let translated = options.to_vec();
    let size = Extent2D::new(320, 240);
    let original =
        project_interactive_frame(vm.scene(), size, &SyntheticAssets, &source, None).unwrap();
    let localized =
        project_interactive_frame(vm.scene(), size, &SyntheticAssets, &translated, Some(0))
            .unwrap();
    let [x, y, width, _] = original.choice_areas[0].rect;
    let check = [x + width + 1, y + 5];
    assert_eq!(original.choice_at(check[0], check[1]), None);
    let input = localized.choice_at(check[0], check[1]);
    assert_eq!(input, Some(Input::Choose(0)));
    let glyph_colors = |frame: &art3m1s_rnscripter::InteractiveFrame<'_>| {
        frame
            .frame
            .draw
            .commands
            .iter()
            .filter(|draw| draw.texture == TextureId(6))
            .map(|draw| draw.color.multiply)
            .collect::<Vec<_>>()
    };
    assert_eq!(glyph_colors(&original), [[0., 1., 0.]]);
    assert_eq!(glyph_colors(&localized), [[1., 0., 0.]; 4]);
    assert_eq!(vm.run(0, input, 100).unwrap(), Yield::End);
    assert_eq!(vm.number(1), 1);
}

#[test]
fn translated_custom_choice_uses_its_script_position_and_button_id() {
    use rnscripter::Input;

    let program = Program::parse(
        r#"*start
setwindow 10,20,16,5,16,18,0,2,0,0,0,#ffffff,0,0,319,239
csel "A",*first
*customsel
selectcolor #ff0000,#00ff00
cselbtn 0,33,120,17
selectbtnwait %1
if %1=33 cselgoto 0
end
*first
mov %2,1
end
"#,
    )
    .unwrap();
    let mut vm = Vm::new(&program);
    assert_eq!(vm.run(0, None, 100).unwrap(), Yield::Button);
    let size = Extent2D::new(320, 240);
    let original =
        project_interactive_frame(vm.scene(), size, &SyntheticAssets, &[], None).unwrap();
    vm.set_text_translator(|text| (text == "A").then(|| "AAAA".to_owned()));
    assert!(vm.set_button_hover(Some(33)));
    let localized =
        project_interactive_frame(vm.scene(), size, &SyntheticAssets, &[], None).unwrap();
    let [x, y, width, _] = original.choice_areas[0].rect;
    assert_eq!([x, y], [120, 17]);
    let check = [x + width + 1, y + 5];
    assert_eq!(original.choice_at(check[0], check[1]), None);
    let input = localized.choice_at(check[0], check[1]);
    assert_eq!(input, Some(Input::Button(33)));
    let glyphs: Vec<_> = localized
        .frame
        .draw
        .commands
        .iter()
        .filter(|draw| draw.texture == TextureId(6))
        .collect();
    assert_eq!(glyphs.len(), 4);
    assert_eq!(glyphs[0].transform.translation.to_array(), [122., 20.]);
    assert!(glyphs.iter().all(|draw| draw.color.multiply == [1., 0., 0.]));
    assert_eq!(vm.run(0, input, 100).unwrap(), Yield::End);
    assert_eq!(vm.number(2), 1);
}

#[test]
fn atlas_copies_stay_above_the_scene_filter() {
    let program = Program::parse(
        r#"*start
monocro #ff0000
bg "background.bmp",1
btndef "background.bmp"
blt 0,0,4,3,0,0,4,3
blt 0,0,4,3,4,0,4,3
blt 6,0,4,3,-2,0,4,3
click
end
"#,
    )
    .unwrap();
    let mut vm = Vm::new(&program);
    assert_eq!(vm.run(0, None, 100).unwrap(), Yield::Advance);
    let projected = project_interactive_frame(
        vm.scene(),
        Extent2D::new(12, 8),
        &SyntheticAssets,
        &[],
        None,
    )
    .unwrap();
    let filter = projected.filter.unwrap();
    assert_eq!(filter.prefix_len, 1);
    let [_, replacement, clipped] = &projected.frame.draw.commands[..] else {
        panic!("expected a filtered background and two visible atlas copies");
    };
    let copy = replacement.shader.as_ref().unwrap();
    assert_eq!(copy.uniforms["source"], [4., 0., 4., 3.]);
    assert_eq!(clipped.transform.translation.to_array(), [8., 0.]);
    assert_eq!(clipped.clip.quad_size, [2., 3.]);
}

#[test]
fn text_sprites_receive_filtered_default_font_while_preserving_spfont() {
    use std::cell::RefCell;

    struct FontRecordingAssets {
        seen: RefCell<Vec<(String, Option<String>, Option<String>)>>,
    }

    impl FrameAssets for FontRecordingAssets {
        fn image(&self, _: ImageSource<'_>) -> Option<FrameTexture<'_>> {
            None
        }

        fn dialogue_font<'a>(&self, script_font: Option<&'a str>) -> Option<&'a str> {
            script_font.map(|_| "filtered.ttf")
        }

        fn text_sprite(
            &self,
            sprite: &rnscripter::Sprite,
            default_font: Option<&str>,
        ) -> Option<FrameTexture<'_>> {
            self.seen.borrow_mut().push((
                sprite.image.clone(),
                sprite.text_font.as_ref().map(|font| font.name.clone()),
                default_font.map(str::to_owned),
            ));
            Some(texture(10))
        }

        fn glyph(
            &self,
            _: DialogueGlyph<'_>,
            _: TextDirection,
            _: bool,
        ) -> Option<GlyphTexture<'_>> {
            None
        }
    }

    let program = Program::parse(
        r#"*start
defaultfont "default.ttf"
lsp 1,":s/20,20;#ffffffTagged",0,0
strsp 2,"Multiline",0,30,10,2,20,20,0,0,0,0,#ffffff
spfont "custom.ttf",16,16,0,0,0,0
lsp 3,":s/20,20;#ffffffExplicit",0,60
print 1
click
end
"#,
    )
    .unwrap();
    let mut vm = Vm::new(&program);
    assert_eq!(vm.run(0, None, 100).unwrap(), Yield::Advance);
    let assets = FontRecordingAssets {
        seen: RefCell::default(),
    };
    let frame = project_frame(vm.scene(), Extent2D::new(320, 240), &assets).unwrap();
    assert_eq!(frame.draw.commands.len(), 3);
    assert_eq!(
        assets.seen.borrow().as_slice(),
        &[
            (
                ":s/20,20;#ffffffExplicit".to_owned(),
                Some("custom.ttf".to_owned()),
                Some("filtered.ttf".to_owned()),
            ),
            (
                "Multiline".to_owned(),
                None,
                Some("filtered.ttf".to_owned()),
            ),
            (
                ":s/20,20;#ffffffTagged".to_owned(),
                None,
                Some("filtered.ttf".to_owned()),
            ),
        ]
    );
}
