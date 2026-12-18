"""Crop Nano Banana 3 statusbar UI icon sheet (4x3) and menubar template silhouette."""
import json
from PIL import Image, ImageDraw
from crop_icons import ROOT, clean_cell

SHEET = ROOT / 'docs/design-assets/generated-icons/sources/statusbar-sheet.png'
MENUBAR_SRC = ROOT / 'docs/design-assets/generated-icons/sources/menubar-source.png'
OUT = ROOT / 'src/assets/icons'
MENUBAR_OUT = ROOT / 'src-tauri/icons/menubar.png'
NAMES = [('eye', 'eye-off'), ('bolt', 'search'), ('external-link', 'sort')]


def main():
    sheet = Image.open(SHEET).convert('RGBA')
    OUT.mkdir(parents=True, exist_ok=True)
    records = []
    preview = Image.new('RGB', (640, 510), '#f4f6f9')
    draw = ImageDraw.Draw(preview)
    for row, names in enumerate(NAMES):
        for col in range(4):
            name, state = names[col // 2], ('default', 'selected')[col % 2]
            region = (
                round(col * sheet.width / 4),
                round(row * sheet.height / 3),
                round((col + 1) * sheet.width / 4),
                round((row + 1) * sheet.height / 3),
            )
            crop, box, areas = clean_cell(sheet.crop(region))
            factor = 104 / max(crop.size)
            scaled = crop.resize(
                (round(crop.width * factor), round(crop.height * factor)),
                Image.Resampling.LANCZOS,
            )
            icon = Image.new('RGBA', (128, 128))
            icon.alpha_composite(scaled, ((128 - scaled.width) // 2, (128 - scaled.height) // 2))
            icon.save(OUT / f'{name}-{state}.png')
            assert icon.getchannel('A').getextrema() == (0, 255)
            assert all(icon.getpixel(p)[3] == 0 for p in [(0, 0), (127, 0), (0, 127), (127, 127)])
            records.append(
                dict(
                    name=name,
                    state=state,
                    cell=list(region),
                    content_bounds=list(box),
                    component_areas=areas,
                    canvas=[128, 128],
                    effective_max=104,
                )
            )
            x, y = col * 160, row * 170
            preview.paste('white', (x + 4, y + 4, x + 156, y + 166))
            preview.paste(icon, (x + 16, y + 5), icon)
            tiny = icon.resize((20, 20), Image.Resampling.LANCZOS)
            preview.paste(tiny, (x + 18, y + 140), tiny)
            draw.text((x + 46, y + 141), name + ' ' + ('on' if col % 2 else 'off'), fill='#53627b')

    preview.save(ROOT / 'docs/design-assets/generated-icons/statusbar-preview.png')

    menubar_raw = Image.open(MENUBAR_SRC).convert('RGBA')
    mb_crop, mb_box, mb_areas = clean_cell(menubar_raw)
    mb_factor = 34 / max(mb_crop.size)
    mb_scaled = mb_crop.resize(
        (round(mb_crop.width * mb_factor), round(mb_crop.height * mb_factor)),
        Image.Resampling.LANCZOS,
    )
    menubar = Image.new('RGBA', (44, 44))
    menubar.alpha_composite(mb_scaled, ((44 - mb_scaled.width) // 2, (44 - mb_scaled.height) // 2))
    menubar.save(MENUBAR_OUT)
    assert menubar.getchannel('A').getextrema() == (0, 255)
    assert all(menubar.getpixel(p)[3] == 0 for p in [(0, 0), (43, 0), (0, 43), (43, 43)])

    (ROOT / 'docs/design-assets/generated-icons/statusbar-crops.json').write_text(
        json.dumps(
            dict(
                source_size=sheet.size,
                icons=records,
                menubar=dict(
                    source_size=menubar_raw.size,
                    content_bounds=list(mb_box),
                    component_areas=mb_areas,
                    canvas=[44, 44],
                    effective_max=34,
                ),
            ),
            indent=2,
        )
    )
    print(f'{len(records)} UI icons + menubar.png (44x44) cropped; all corners transparent')


if __name__ == '__main__':
    main()
