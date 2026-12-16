"""Crop the generated 4x5 sheet. Keep ALL substantial components, not just the largest."""
from collections import deque
from pathlib import Path
import json
from PIL import Image, ImageFilter, ImageDraw

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / 'docs/design-assets/generated-icons/sources/icon-sheet.png'
OUT = ROOT / 'src/assets/icons'
NAMES = [('codex', 'google'), ('claude', 'settings'), ('brand', 'refresh'), ('clock', 'check'), ('warning', 'close')]


def clean_cell(cell):
    alpha = cell.getchannel('A')
    w, h = cell.size
    data = alpha.tobytes()
    seen = set()
    retained = Image.new('L', cell.size)
    pixels = retained.load()
    areas = []
    for i, a in enumerate(data):
        if a < 192 or i in seen:
            continue
        seen.add(i)
        queue, component = deque([i]), []
        while queue:
            j = queue.popleft()
            component.append(j)
            x, y = j % w, j // w
            for xx, yy in ((x-1,y), (x+1,y), (x,y-1), (x,y+1)):
                k = yy*w+xx
                if 0 <= xx < w and 0 <= yy < h and k not in seen and data[k] >= 192:
                    seen.add(k)
                    queue.append(k)
        if len(component) >= 64:
            areas.append(len(component))
            for j in component:
                pixels[j % w, j // w] = 255
    # Two-pixel fringe keeps original antialiasing next to real strokes.
    fringe = retained.filter(ImageFilter.MaxFilter(5))
    from PIL import ImageChops
    cell.putalpha(ImageChops.multiply(alpha, fringe))
    box = cell.getbbox()
    assert box is not None
    return cell.crop(box), box, areas


def main():
    sheet = Image.open(SOURCE).convert('RGBA')
    OUT.mkdir(parents=True, exist_ok=True)
    records = []
    preview = Image.new('RGB', (640, 850), '#f4f6f9')
    draw = ImageDraw.Draw(preview)
    for row, names in enumerate(NAMES):
        for col in range(4):
            name, state = names[col // 2], ('default', 'selected')[col % 2]
            region = (round(col*sheet.width/4), round(row*sheet.height/5), round((col+1)*sheet.width/4), round((row+1)*sheet.height/5))
            crop, box, areas = clean_cell(sheet.crop(region))
            factor = 104 / max(crop.size)
            scaled = crop.resize((round(crop.width*factor), round(crop.height*factor)), Image.Resampling.LANCZOS)
            icon = Image.new('RGBA', (128,128))
            icon.alpha_composite(scaled, ((128-scaled.width)//2, (128-scaled.height)//2))
            icon.save(OUT / f'{name}-{state}.png')
            assert icon.getchannel('A').getextrema() == (0,255)
            assert all(icon.getpixel(p)[3] == 0 for p in [(0,0),(127,0),(0,127),(127,127)])
            records.append(dict(name=name,state=state,cell=list(region),content_bounds=list(box),component_areas=areas,canvas=[128,128],effective_max=104))
            x,y=col*160,row*170
            preview.paste('white',(x+4,y+4,x+156,y+166))
            preview.paste(icon,(x+16,y+5),icon)
            tiny=icon.resize((20,20),Image.Resampling.LANCZOS)
            preview.paste(tiny,(x+18,y+140),tiny)
            draw.text((x+46,y+141), name+' '+('on' if col%2 else 'off'),fill='#53627b')
    preview.save(ROOT / 'docs/design-assets/generated-icons/crop-preview.png')
    (ROOT / 'docs/design-assets/generated-icons/crops.json').write_text(json.dumps(dict(source_size=sheet.size,method='alpha>=192 component area>=64; union all retained parts; preserve 2px original antialias fringe; fit longest dimension to 104 on transparent 128 canvas',icons=records),indent=2))
    print(f'{len(records)} icons cropped; all corners transparent')

if __name__ == '__main__':
    main()
