"""Crop the generated analytics pair with the same alpha/component rules as the main set."""
import json
from PIL import Image, ImageDraw
from crop_icons import ROOT, clean_cell

sheet = Image.open(ROOT / 'docs/design-assets/generated-icons/sources/usage-sheet.png').convert('RGBA')
preview = Image.new('RGB', (320,170), 'white')
draw = ImageDraw.Draw(preview)
records = []
for col, state in enumerate(('default','selected')):
    region = (round(col*sheet.width/2),0,round((col+1)*sheet.width/2),sheet.height)
    crop, box, areas = clean_cell(sheet.crop(region))
    factor = 104/max(crop.size)
    scaled = crop.resize((round(crop.width*factor),round(crop.height*factor)),Image.Resampling.LANCZOS)
    icon = Image.new('RGBA',(128,128))
    icon.alpha_composite(scaled,((128-scaled.width)//2,(128-scaled.height)//2))
    assert len(areas) == 3, areas
    assert icon.getchannel('A').getextrema() == (0,255)
    icon.save(ROOT / f'src/assets/icons/usage-{state}.png')
    preview.paste(icon,(col*160+16,0),icon)
    tiny = icon.resize((20,20),Image.Resampling.LANCZOS)
    preview.paste(tiny,(col*160+18,140),tiny)
    draw.text((col*160+46,143),state,fill='#69788f')
    records.append(dict(state=state,cell=region,content_bounds=box,component_areas=areas,canvas=[128,128],effective_max=104))
preview.save(ROOT/'docs/design-assets/generated-icons/usage-preview.png')
(ROOT/'docs/design-assets/generated-icons/usage-crops.json').write_text(json.dumps(dict(source_size=sheet.size,icons=records),indent=2))
print('Usage pair: 3 bars retained per icon, RGBA 128x128')
