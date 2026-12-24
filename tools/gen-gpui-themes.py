#!/usr/bin/env python3
"""Regenerate assets/themes-gpui.js from gpui-kit's JSON themes (same .theme text format as themes.js).

Usage: tools/gen-gpui-themes.py [path-to-gpui-kit]

gpui-kit describes ~140 optional tokens with alpha; feather-code wants ~37 opaque ones. Alpha is composited
over the theme background, gradients are flattened, missing tokens follow gpui-kit's own fallbacks, and text colors are nudged toward
black or white only when they would otherwise fall below a minimum contrast.
"""
import json, pathlib, re, sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
KIT = pathlib.Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT.parent / 'gpui-kit'

# The default theme names Tailwind colors instead of using hex values.
TAILWIND = {
    'white': '#ffffff', 'black': '#000000',
    **{f'neutral-{k}': v for k, v in {
        50: '#fafafa', 100: '#f5f5f5', 200: '#e5e5e5', 300: '#d4d4d4', 400: '#a3a3a3', 500: '#737373',
        600: '#525252', 800: '#262626', 900: '#171717', 950: '#0a0a0a'}.items()},
    'red-300': '#fca5a5', 'red-400': '#f87171', 'red-500': '#ef4444', 'red-600': '#dc2626',
    'green-300': '#86efac', 'green-400': '#4ade80', 'green-500': '#22c55e', 'green-600': '#16a34a',
    'blue-300': '#93c5fd', 'blue-400': '#60a5fa', 'blue-600': '#2563eb',
    'yellow-300': '#fde047', 'yellow-400': '#facc15', 'yellow-500': '#eab308', 'yellow-600': '#ca8a04',
    'purple-300': '#d8b4fe', 'purple-400': '#c084fc', 'purple-600': '#9333ea',
    'cyan-300': '#67e8f9', 'cyan-400': '#22d3ee', 'cyan-500': '#06b6d4', 'cyan-600': '#0891b2',
}

# Changes to converted themes. Default Dark keeps its black, white and grays and gets brighter accents and
# syntax colors.
OVERRIDES = {
    'default-dark': {
        'good': '#9be963', 'bad': '#ff7a85', 'dir': '#ffd014', 'exec': '#9be963', 'archive': '#fbad60',
        'image': '#cc7bf4', 'media': '#70b8ff', 'doc': '#ffd014', 'code': '#5eeded',
        'syn_plain': '#eaecf0', 'syn_punctuation': '#eaecf0', 'syn_comment': '#818898',
        'syn_number': '#5eeded', 'syn_type': '#fbad60', 'syn_attribute': '#fbad60', 'syn_property': '#ff7a85',
        'syn_bracket1': '#ffd014', 'syn_bracket2': '#f6c3d7', 'syn_bracket3': '#2bc6a5',
    },
}


def parse(value):
    """'#rgb', '#rrggbb', '#rrggbbaa' or a Tailwind name with optional '/opacity' -> (r, g, b, a)."""
    if 'gradient(' in value:
        # FLTK fills are flat: use the average of the gradient's stops.
        stops = [parse(h) for h in re.findall(r'#[0-9a-fA-F]{3,8}', value)]
        return (*(round(sum(c[i] for c in stops) / len(stops)) for i in range(3)),
                sum(c[3] for c in stops) / len(stops))
    name, _, opacity = value.strip().partition('/')
    name = TAILWIND.get(name, name)
    h = name.lstrip('#')
    if not name.startswith('#') or len(h) not in (3, 6, 8):
        raise ValueError(f'unsupported color {value!r}')
    if len(h) == 3:
        h = ''.join(c * 2 for c in h)
    rgba = [int(h[i:i + 2], 16) for i in range(0, len(h), 2)]
    a = rgba[3] / 255 if len(rgba) == 4 else 1.0
    if opacity:
        a *= int(opacity) / 100
    return (*rgba[:3], a)


def over(fg, bg):
    """Composite an RGBA color over an opaque one."""
    a = fg[3]
    return tuple(round(fg[i] * a + bg[i] * (1 - a)) for i in range(3))


def mix(a, b, t):
    return tuple(round(a[i] + (b[i] - a[i]) * t) for i in range(3))


def luminance(c):
    lin = [(v / 255 / 12.92) if v <= 10 else ((v / 255 + 0.055) / 1.055) ** 2.4 for v in c]
    return 0.2126 * lin[0] + 0.7152 * lin[1] + 0.0722 * lin[2]


def contrast(a, b):
    hi, lo = sorted((luminance(a), luminance(b)), reverse=True)
    return (hi + 0.05) / (lo + 0.05)


def legible(color, backgrounds, ratio):
    """Keep `color` if it reads on every background, else move it toward black or white until it does."""
    worst = lambda c: min(contrast(c, bg) for bg in backgrounds)
    if worst(color) >= ratio:
        return color
    target = max(((0, 0, 0), (255, 255, 255)), key=worst)
    for step in range(1, 21):
        candidate = mix(color, target, step / 20)
        if worst(candidate) >= ratio:
            return candidate
    return target


def convert(theme):
    colors = theme['colors']
    bg = over(parse(colors['background']), (255, 255, 255) if theme['mode'] == 'light' else (0, 0, 0))

    def get(*keys, default=None):
        for key in keys:
            if key in colors:
                c = parse(colors[key])
                if c[3] > 0:
                    return over(c, bg)
        return default

    def distinct(keys, default, ratio=1.035):
        """First listed token that is visibly different from the background."""
        for key in keys:
            c = get(key)
            if c and contrast(c, bg) >= ratio:
                return c
        return default

    fg = legible(get('foreground'), [bg], 4.5)
    panel = distinct(['sidebar.background', 'tab_bar.background', 'title_bar.background',
                      'secondary.background', 'muted.background'], mix(bg, fg, 0.05))
    # Some palettes put a mid-tone "secondary" on the chrome; a panel must still carry body text.
    if contrast(fg, panel) < 4.5:
        panel = mix(bg, fg, 0.05)
    text = legible(fg, [bg, panel], 4.5)
    row_alt = distinct(['list.even.background', 'muted.background'], mix(bg, text, 0.05), 1.02)
    if contrast(text, row_alt) < 4.5:
        row_alt = mix(bg, text, 0.04)
    dim = legible(get('muted.foreground', default=mix(text, bg, 0.35)), [bg, panel], 3.5)
    faint = legible(mix(dim, bg, 0.4), [bg, panel], 2.0)

    primary = get('primary.background', default=text)
    accent = legible(primary, [bg, panel], 3.0)
    on_primary = get('primary.foreground', default=bg)
    accent_fg = legible(on_primary, [primary], 4.5)

    def tint(base, amount):
        """A selection fill: the theme's accent washed over `base`, never so strong that text is lost."""
        while amount > 0.08:
            c = mix(base, accent, amount)
            if contrast(text, c) >= 4.5:
                return c
            amount -= 0.04
        return mix(base, accent, 0.08)

    sel_bg = tint(panel, 0.24)
    button = distinct(['secondary.background'], mix(bg, text, 0.09))
    field = distinct(['popover.background'], mix(bg, text, 0.035), 1.02)
    if contrast(text, field) < 4.5:
        field = mix(bg, text, 0.035)
    menu = get('popover.background', default=panel)

    border = get('border', default=mix(bg, text, 0.15))
    grid = border if contrast(border, bg) >= 1.12 else mix(bg, text, 0.12)
    outline = get('input.border', default=border)
    if contrast(outline, bg) < 1.25:
        outline = mix(bg, text, 0.18)

    def hue(key, fallback=None):
        return legible(get(key, default=fallback or text), [bg, panel], 3.0)

    red, green, blue = hue('base.red'), hue('base.green'), hue('base.blue')
    yellow, magenta, cyan = hue('base.yellow'), hue('base.magenta'), hue('base.cyan')

    out = {
        'bg': bg, 'panel': panel, 'row_alt': row_alt, 'grid': grid, 'outline': outline,
        'bar': get('title_bar.background', default=panel),
        'section': distinct(['list.hover.background', 'accent.background'], mix(panel, text, 0.07), 1.06),
        'text': text, 'dim': dim, 'faint': faint, 'heading': text,
        'accent': accent, 'accent_bg': primary, 'accent_fg': accent_fg,
        'ring': legible(get('ring', default=accent), [bg], 2.0),
        'sel_bg': sel_bg, 'sel_fg': legible(text, [sel_bg], 4.5),
        'cursor': legible(get('caret', default=accent), [field], 3.0),
        'button': button, 'button_fg': legible(get('secondary.foreground', default=text), [button], 4.5),
        'field': field, 'field_fg': legible(text, [field], 4.5),
        'menu': menu, 'menu_fg': legible(get('popover.foreground', default=text), [menu], 4.5),
        'scroll': legible(get('scrollbar.thumb.background', default=faint), [bg, panel], 1.5),
        'good': green, 'bad': red, 'dir': yellow, 'link': legible(get('link', 'link.foreground', default=blue), [bg, panel], 3.0),
        'exec': green, 'archive': legible(mix(red, yellow, 0.5), [bg, panel], 3.0),
        'image': magenta, 'media': blue, 'doc': yellow, 'code': cyan,
    }
    # section doubles as a hover fill behind normal text.
    if contrast(text, out['section']) < 4.5:
        out['section'] = mix(panel, text, 0.06)
    return out


def slug(name):
    return re.sub(r'[^a-z0-9]+', '-', name.lower()).strip('-')


def main():
    default = KIT / 'crates/component/src/theme/default-theme.json'
    extra = sorted((KIT / 'themes').glob('*.json'))
    if not default.is_file() or not extra:
        sys.exit(f'No gpui-kit themes in {KIT}. Pass the gpui-kit folder as the first argument.')
    sources = [default, *extra]
    themes = {}
    for source in sources:
        for theme in json.loads(source.read_text())['themes']:
            ident = slug(theme['name'])
            assert ident not in themes, f'duplicate theme id {ident}'
            lines = [f"name={theme['name']}", f"appearance={theme['mode']}",
                     f"radius={theme.get('radius', 6)}", 'caps=no', 'mono=no', 'lines=no']
            colors = {k: f'#{v[0]:02x}{v[1]:02x}{v[2]:02x}' for k, v in convert(theme).items()}
            colors.update(OVERRIDES.get(ident, {}))
            lines += [f'{k}={v}' for k, v in colors.items()]
            themes[ident] = '\n'.join(lines) + '\n'
    if not themes:
        sys.exit(f'No themes matched in {KIT}. assets/themes-gpui.js was not changed.')
    out = ROOT / 'assets/themes-gpui.js'
    out.write_text(
        '// Generated by tools/gen-gpui-themes.py from gpui-kit (Apache-2.0, https://github.com/longbridge/gpui-kit).\n'
        '// Palettes keep their original authors\' credit in gpui-kit/themes/*.json. Do not edit.\n'
        'export const GPUI = ' + json.dumps(themes, indent=0) + ';\n')
    print(len(themes), 'themes ->', out)


if __name__ == '__main__':
    main()
