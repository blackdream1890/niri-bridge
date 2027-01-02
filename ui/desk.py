# SPDX-License-Identifier: GPL-3.0-or-later
"""Saved desks. Keep mobile addresses and pairing material on the host."""
import copy
import json
import re
from itertools import combinations

import gi
gi.require_version('Gtk', '3.0')
from gi.repository import Gtk

from canvas import ScreenCanvas, rounded
import desk_choices as choices
from desk_health import captions, screens_changed, local_for_host, local_networks
from i18n import _
from model import OperationError, lan_peer_address, phone_peer, split_endpoint
from phone import combo, read_private, row, save_private

LEGACY = ''
SIDES = ('left', 'right', 'top', 'bottom')


def mobile(s):
    return s['id'].startswith('m-')


def bounds(group):
    return (min(s['x'] for s in group), min(s['y'] for s in group),
            max(s['x'] + s['width'] for s in group), max(s['y'] + s['height'] for s in group))


def translated(screens, key, dx, dy):
    return [dict(s, x=s['x'] + round(dx), y=s['y'] + round(dy)) if s['id'] == key else s for s in screens]


def seams(screens):
    """One positive-length intersection, identified by the two output IDs."""
    for a, b in combinations(screens, 2):
        x, y = max(a['x'], b['x']), max(a['y'], b['y'])
        r = min(a['x'] + a['width'], b['x'] + b['width'])
        d = min(a['y'] + a['height'], b['y'] + b['height'])
        if x < r and y < d:
            raise ValueError(_('Screens overlap. Move them apart.'))
        if a['id'] == b['id']:
            continue
        if x == r and y < d:
            left, right = (a, b) if a['x'] < b['x'] else (b, a)
            yield left, 'right', right, 'left', (x, y, x, d)
        if y == d and x < r:
            top, bottom = (a, b) if a['y'] < b['y'] else (b, a)
            yield top, 'bottom', bottom, 'top', (x, y, r, y)


def validate_map(screens):
    if not 2 <= len(screens) <= 32:
        raise ValueError(_('Choose at least two devices.'))
    seen, edges = set(), {}
    for s in screens:
        key, out = s['id'], s['output']
        if (set(s) != {'id', 'output', 'label', 'x', 'y', 'width', 'height'}
                or not re.fullmatch(r'[0-9a-f]{64}|m-[0-9a-f]{32}', key)
                or any(type(s[k]) is not int or abs(s[k]) > 1000000 for k in ('x', 'y'))
                or any(type(s[k]) is not int or not 64 <= s[k] <= 32768 for k in ('width', 'height'))
                or any(not t.strip() or not t.isprintable() or len(t.encode()) > 128 for t in (out, s['label']))
                or (mobile(s) and out != 'Android') or (key, out) in seen):
            raise ValueError(_('Check the display names and sizes.'))
        seen.add((key, out))
        edges.setdefault(key, [])
    for a, _sa, b, _sb, _line in seams(screens):
        for s, other in ((a, b), (b, a)):
            edges[s['id']].append(other['id'])
    reached = {screens[0]['id']}
    for _i in edges:
        reached.update(v for k in list(reached) for v in edges[k])
    if reached != set(edges) or any(not 1 <= len(v) <= 16 for v in edges.values()):
        raise ValueError(_('Drag each device against another screen. Corners alone do not connect.'))


def tangent_offset(moving, fixed, vertical, distance, low, high, start, end):
    """Subtract the shifts that would put any two real outputs on top of each other."""
    def axes(rect):
        x, y, r, b = rect
        return (x, r, y, b) if vertical else (y, b, x, r)
    gaps = [(low-end+1, high-start-1)]
    for m in moving:
        l, r, t, b = axes(m)
        for f in fixed:
            left, right, top, bottom = axes(f)
            if r+distance <= left or l+distance >= right:
                continue
            lo, hi = top-b, bottom-t
            gaps = [(a, z) for x, y in gaps for a, z in ((x, min(y, lo)), (max(x, hi), y)) if a <= z]
            if not gaps:
                return None
    # Prefer at least 64 logical pixels of contact. Narrower gaps are usable
    # when a larger span is geometrically impossible.
    wide = [(max(x, low-end+64), min(y, high-start-64)) for x, y in gaps]
    wide = [(x, y) for x, y in wide if x <= y]
    gaps = wide or gaps
    align = (low-start, high-end, round((low+high-start-end)/2))
    aligned = [n for n in align if abs(n) <= 60 and any(a <= n <= b for a, b in gaps)]
    return min(aligned or [max(a, min(0, b)) for a, b in gaps], key=abs)


def snap(screens, key, dx, dy):
    """Snap the entire desktop. Never change its internal monitor geometry."""
    moved = translated(screens, key, dx, dy)
    moving = [bounds([s]) for s in moved if s['id'] == key]
    fixed = [bounds([s]) for s in moved if s['id'] != key]
    candidates = []
    for l, t, r, b in moving:
        for x, y, x1, y1 in fixed:
            for vertical, distance, low, high, start, end in (
                    (True, x1-l, y, y1, t, b), (True, x-r, y, y1, t, b),
                    (False, y1-t, x, x1, l, r), (False, y-b, x, x1, l, r)):
                shift = tangent_offset(moving, fixed, vertical, distance, low, high, start, end)
                if shift is None:
                    continue
                sx, sy = (distance, shift) if vertical else (shift, distance)
                candidates.append((sx*sx + sy*sy, sx, sy))
    if not candidates:
        return screens
    _cost, sx, sy = min(candidates)
    return translated(moved, key, sx, sy)


def group(key, name, outputs, offset=0):
    screens = [dict(id=key, label=name, output=out, **{k: int(o[k]) for k in ('x', 'y', 'width', 'height')})
               for out, o in outputs.items()]
    if not screens:
        raise ValueError(_('Choose a display first.'))
    l, t, _r, _b = bounds(screens)
    return translated(screens, key, offset-l, -t)


def arrange(groups, vertical=False):
    """Pack whole computers. Use a real outer output on each side of a gap."""
    result = []
    axis, cross = ('y', 'x') if vertical else ('x', 'y')
    length, breadth = ('height', 'width') if vertical else ('width', 'height')
    for items in groups:
        if not result:
            result.extend(items)
            continue
        near = min(items, key=lambda s: (s[axis], s[cross], s['output']))
        far = max(result, key=lambda s: (s[axis]+s[length], -s[cross], s['output']))
        distance = far[axis]+far[length]-near[axis]
        middle = far[cross]-near[cross]+(far[breadth]-near[breadth])/2
        dx, dy = (middle, distance) if vertical else (distance, middle)
        result.extend(translated(items, near['id'], dx, dy))
    return result


def reorder(screens, key, target, side):
    """Insert before/after a neighbor when the requested place is occupied."""
    groups = device_groups(screens)
    vertical = side in ('top', 'bottom')
    axis = 'y' if vertical else 'x'
    keys = sorted((k for k in groups if k != key), key=lambda k: min(s[axis] for s in groups[k]))
    keys.insert(keys.index(target) + int(side in ('right', 'bottom')), key)
    return arrange([groups[k] for k in keys], vertical)


def fit_detected(screens, displays, phones):
    """Keep each group by its former neighbor. Never move a missing screen."""
    groups = device_groups(screens)
    result = screens
    for key, old in groups.items():
        if key in displays:
            fresh = group(key, old[0]['label'], displays[key])
        elif key in phones:
            _status, w, h = phones[key]
            s = old[0]
            if not w or not h or (w > h) == (s['width'] > s['height']):
                continue
            fresh = [dict(s, width=s['height'], height=s['width'])]
        else:
            continue
        x, y, r, b = bounds(old)
        xx, yy, rr, bb = bounds(fresh)
        fresh = translated(fresh, key, (x+r-xx-rr)/2, (y+b-yy-bb)/2)
        if sorted(fresh, key=lambda s:s['output']) == sorted(old, key=lambda s:s['output']):
            continue
        trial = [s for s in result if s['id'] != key] + fresh
        result = snap(trial, key, 0, 0)
    # Keep every untouched device in place, including absent ones. An
    # invalid preview stays editable and cannot be applied. Only an explicit
    # Line up or insertion may reposition multiple groups.
    return result


def ordered_positions(live, draft):
    """Reordering the preview must never reorder the host's seam identifiers."""
    def key(s):
        return s['id'], s['output']
    indexed = {key(s): s for s in draft}
    if len(indexed) != len(live) or len(indexed) != len(draft):
        return None
    positions = []
    for original in live:
        moved = indexed.get(key(original))
        if not moved or dict(moved, x=original['x'], y=original['y']) != original:
            return None
        positions.append([moved['x'], moved['y']])
    return positions


def validate(doc, identity=None):
    if (set(doc) != {'version', 'selected', 'profiles'} or doc['version'] != 1
            or not isinstance(doc['profiles'], list) or len(doc['profiles']) > 32):
        raise ValueError
    names = set()
    for p in doc['profiles']:
        if (set(p) - {'shared_edit'} != {'name', 'hub', 'address', 'members', 'screens', 'android'} or type(p.get('shared_edit', False)) is not bool
                or not p['name'].strip() or not p['name'].isprintable() or len(p['name'].encode()) > 128
                or p['name'] in names or p['hub'] not in p['members'] or len(p['members']) > 12
                or not isinstance(p['android'], dict) or len(p['android']) > 8):
            raise ValueError
        names.add(p['name'])
        addr, port = split_endpoint(p['address'])
        if addr != '0.0.0.0':
            lan_peer_address(addr)
        if not 1024 <= port <= 65535 or p['address'] != f'{addr}:{port}':
            raise ValueError
        validate_map(p['screens'])
        if sorted(set(s['id'] for s in p['screens'] if not mobile(s))) != sorted(p['members']):
            raise ValueError
        if identity:
            targets = {s['id'] for s in p['screens'] if mobile(s)}
            if (identity not in p['members'] or (p['hub'] == identity and targets != set(p['android']))
                    or (p['hub'] != identity and (p['android'] or addr == '0.0.0.0'))):
                raise ValueError
        for key, m in p['android'].items():
            if (key != 'm-'+phone_peer(m['address'], m['pin'])[1][:32]
                    or set(m) - {'address', 'pin', 'native_buttons'} or type(m.get('native_buttons', False)) is not bool):
                raise ValueError
    if doc['selected'] and doc['selected'] not in names:
        raise ValueError


def draw_map(canvas, cr, screens, online, selected=None, dragging=False):
    w, h = canvas.get_allocated_width(), canvas.get_allocated_height()
    l, t, r, b = bounds(screens)
    if not dragging:
        z = min((w-68)/(r-l), (h-100)/(b-t))
        canvas.transform = z, (w-z*(l+r))/2, (h-z*(b+t))/2-8
    z, ox, oy = canvas.transform
    cr.set_source_rgb(.063, .086, .126)
    rounded(cr, 0, 0, w, h, 12)
    cr.fill()
    canvas.hit_rects = []
    for s in screens:
        x, y, sw, sh = ox+s['x']*z, oy+s['y']*z, s['width']*z, s['height']*z
        canvas.hit_rects.append((x, y, sw, sh, s['id']))
        ready = s['id'] in online
        tint = (.77, .68, 1) if mobile(s) else (.44, .74, 1)
        rounded(cr, x+4, y+4, max(2, sw-8), max(2, sh-8), min(9, sw/5, sh/5))
        cr.set_source_rgb(*((.23, .19, .37) if mobile(s) else (.12, .21, .32)) if ready else (.12, .15, .20))
        cr.fill_preserve()
        cr.set_source_rgb(*((.94, .97, 1) if s['id'] == selected else tint if ready else (.46, .52, .6)))
        cr.set_line_width(2.4 if s['id'] == selected else 1.3)
        cr.set_dash([] if ready else [5, 4])
        cr.stroke()
        cr.set_dash([])
        if mobile(s):
            cr.set_source_rgb(*tint)
            cr.rectangle(x+sw*.36, y+sh-12, sw*.28, 2)
            cr.fill()
        label = s['label']
        state = getattr(canvas, 'desk_captions', {}).get(s['id'])
        if sw < 90 or sh < 62:
            tx = max(0, min(w-112, x+sw/2-56))
            canvas.text(cr, label, tx, y+sh+4, 112, 10, tint, True)
            if state:
                canvas.text(cr, state, tx, y+sh+20, 112, 9, (.74, .79, .86))
        else:
            canvas.text(cr, label, x+6, y+sh/2-22, sw-12, 12, (.93, .96, 1), True)
            caption = (s['output'] if not mobile(s) else _('Online')) if ready else _('Offline')
            canvas.text(cr, state or caption, x+5, y+sh/2+4, sw-10, 10, (.74, .79, .86))
    try:
        links = list(seams(screens))
    except ValueError:
        return False
    for a, _sa, other, _sb, (x, y, x1, y1) in links:
        if a['id'] in online and other['id'] in online:
            cr.set_source_rgb(*((.77, .66, 1) if mobile(a) or mobile(other) else (.31, .9, .77)))
            cr.set_line_width(4)
            cr.move_to(ox+x*z, oy+y*z)
            cr.line_to(ox+x1*z, oy+y1*z)
            cr.stroke()
    return False


class DeskCanvas(ScreenCanvas):
    def __init__(self):
        super().__init__()
        self.screens, self.online, self.focus_id = [], set(), None
        self.set_tooltip_text(_('Drag a device to any free screen edge.'))

    def draw(self, widget, cr):
        if self.screens:
            return draw_map(self, cr, self.screens, self.online, self.focus_id, bool(self.drag))
        return False

    def press(self, widget, event):
        if event.button == 1:
            for x, y, w, h, key in self.hit_rects:
                if x <= event.x <= x+w and y <= event.y <= y+h:
                    self.focus_id = key
                    self.drag = (event.x, event.y, self.screens)
                    self.queue_draw()
                    return True
        return False

    def motion(self, widget, event):
        if self.drag:
            x, y, base = self.drag
            z = self.transform[0]
            dx, dy = (event.x-x)/z, (event.y-y)/z
            self.screens = snap(base, self.focus_id, dx, dy)
            # Pointing at the center of an occupied display previews insertion.
            _z, ox, oy = self.transform
            px, py = (event.x-ox)/z, (event.y-oy)/z
            for target in base:
                if target['id'] == self.focus_id:
                    continue
                u, v = (px-target['x'])/target['width'], (py-target['y'])/target['height']
                if .2 < u < .8 and .2 < v < .8:
                    vertical = abs(dy) > abs(dx)
                    side = ('top' if v < .5 else 'bottom') if vertical else ('left' if u < .5 else 'right')
                    self.screens = reorder(base, self.focus_id, target['id'], side)
                    break
            self.queue_draw()
        return bool(self.drag)

    def release(self, widget, event):
        if self.drag:
            self.drag = None
            self.emit('layout-changed')
            self.queue_draw()
            return True
        return False


def action(title, callback):
    button = Gtk.Button(label=title)
    button.connect('clicked', callback)
    return button


def entry(value='', hint=''):
    field = Gtk.Entry()
    field.set_text(value)
    field.set_placeholder_text(hint)
    field.get_accessible().set_name(hint)
    field.set_hexpand(True)
    return field


def selected(doc, name):
    return next((p for p in doc['profiles'] if p['name'] == name), None)


def device_groups(screens):
    return {s['id']: [t for t in screens if t['id'] == s['id']] for s in screens}


def add_mobile(parent, mobiles, groups, key=None):
    dialog = Gtk.Dialog(title=_('Android phone or tablet'), transient_for=parent, modal=True)
    dialog.get_style_context().add_class('niri-bridge')
    dialog.add_buttons(_('Cancel'), Gtk.ResponseType.CANCEL, _('Save'), Gtk.ResponseType.OK)
    area = dialog.get_content_area()
    area.set_border_width(18)
    area.set_spacing(12)
    existing = mobiles.get(key, {})
    label = entry(groups[key][0]['label'] if key else _('Phone'), _('Device name'))
    address = entry(existing.get('address', ''), _('Phone address'))
    pin = entry(existing.get('pin', ''), _('Certificate fingerprint'))
    pin.set_width_chars(36)
    pin.set_editable(not key)
    tablet = Gtk.CheckButton(label=_('Tablet'))
    if not key:
        def set_default_name(check):
            if label.get_text() in (_('Phone'), _('Tablet')):
                label.set_text(_('Tablet') if check.get_active() else _('Phone'))
        tablet.connect('toggled', set_default_name)
    landscape = Gtk.CheckButton(label=_('Landscape'))
    native = Gtk.CheckButton(label=_('Native mouse buttons'))
    native.set_active(existing.get('native_buttons', False))
    if key:
        s = groups[key][0]
        tablet.set_active(min(s['width'], s['height']) > 500)
        landscape.set_active(s['width'] > s['height'])
    error = Gtk.Label(xalign=0)
    for widget in (row(_('Device name'), label), row(_('Phone address'), address),
                   row(_('Certificate fingerprint'), pin), row(tablet, landscape), native, error):
        area.pack_start(widget, False, False, 0)
    dialog.show_all()
    while dialog.run() == Gtk.ResponseType.OK:
        try:
            ip, fp = phone_peer(address.get_text(), pin.get_text())
            name = label.get_text().strip()
            ident = 'm-'+fp[:32]
            if not name or not name.isprintable() or len(name.encode()) > 128:
                raise ValueError(_('Check the display names and sizes.'))
            if (ident in mobiles and ident != key) or any(m['address'] == ip for k, m in mobiles.items() if k != key):
                raise ValueError(_('This Android device is already on the desk.'))
            mobiles[ident] = dict(address=ip, pin=fp, native_buttons=native.get_active())
            w, h = (760, 1080) if tablet.get_active() else (354, 780)
            if landscape.get_active():
                w, h = h, w
            groups[ident] = [dict(id=ident, label=name, output='Android', x=0, y=0, width=w, height=h)]
            break
        except (OperationError, ValueError) as exc:
            error.set_text(str(exc))
    dialog.destroy()


def host_addresses(profiles, local, old):
    # Conflicting history is not a default. The edited desk always wins.
    values = {}
    for profile in profiles:
        if profile['hub'] != local:
            values.setdefault(profile['hub'], set()).add(profile['address'])
    known = {key: split_endpoint(next(iter(group))) if len(group) == 1 else ('', 42420)
             for key, group in values.items()}
    if old:
        known[old['hub']] = split_endpoint(old['address'])
    return known


class DeskPanel:
    def __init__(self, window, page, original):
        self.window, self.original = window, original
        self.document = dict(version=1, selected='', profiles=[])
        self.saved = self.raw = self.revision = self.live = self.draft = None
        self.start_preview = False
        self.identity, self.choice = '', LEGACY
        self.dirty = self.loading = self.invalid = False
        self.selector = combo(_('Desk'))
        self.selector.set_hexpand(True)
        self.selector.connect('changed', self.choose)
        self.new = action(_('Choose devices'), self.pick_devices)
        self.new.get_style_context().add_class('suggested-action')
        self.join = action(_('Join a desk'), self.join_desk)
        self.edit_btn = action(_('Edit'), lambda *_unused: self.edit(False))
        self.delete = action(_('Remove desk'), self.remove)
        self.header = row(self.selector, self.new, self.join, self.edit_btn, self.delete)
        page.pack_start(self.header, False, False, 0)
        self.network_message = ''
        self.network_label = Gtk.Label(xalign=0, hexpand=True, wrap=True, max_width_chars=50)
        self.reconnect = action(_('Reconnect Wi-Fi'), window.reconnect_wifi)
        self.reconnect.get_style_context().add_class('suggested-action')
        self.preview = action(_('Preview desk'), window.preview_desk)
        self.preview.get_style_context().add_class('suggested-action')
        self.network_row = row(self.network_label, self.reconnect, self.preview)
        page.pack_start(self.network_row, False, False, 0)
        self.box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
        self.canvas = DeskCanvas()
        self.canvas.set_size_request(340, 315)
        self.canvas.connect('layout-changed', self.changed)
        self.box.pack_start(self.canvas, True, True, 0)
        self.device = combo(_('Move device'))
        self.device.set_hexpand(True)
        self.device.connect('changed', self.focus)
        self.anchor = combo(_('Next to'))
        self.anchor.set_hexpand(True)
        self.side = combo(_('Position'))
        for ident, text in zip(SIDES, (_('Left'), _('Right'), _('Above'), _('Below'))):
            self.side.append(ident, text)
        self.side.set_active_id('right')
        self.position = row(self.device, _('beside'), self.anchor, self.side, action(_('Move'), self.move))
        self.box.pack_start(self.position, False, False, 0)
        self.refresh = action(_('Use detected screens'), self.detect)
        self.auto = action(_('Line up'), self.line_up)
        self.hint = Gtk.Label(xalign=0)
        self.hint.set_line_wrap(True)
        self.hint.set_hexpand(True)
        self.hint.set_max_width_chars(46)
        self.hint.get_style_context().add_class('muted')
        self.reset = action(_('Discard changes'), self.discard)
        self.apply = action(_('Apply desk'), self.commit)
        self.apply.get_style_context().add_class('suggested-action')
        page.pack_start(self.box, True, True, 0)
        self.footer = row(self.hint, self.refresh, self.auto, self.reset, self.apply)
        page.pack_start(self.footer, False, False, 0)

    @property
    def path(self):
        return self.window.model.config.with_name('desks.json')

    @property
    def active(self):
        return (self.saved or {}).get('selected', '')

    @property
    def leader(self):
        return self.draft and self.draft['hub'] == self.identity

    def load(self, config):
        if self.dirty or not config:
            return
        self.identity = (config.get('identity') or {}).get('fingerprint', '').replace(':', '').lower()
        try:
            self.raw = read_private(self.path)
            doc = json.loads(self.raw) if self.raw is not None else dict(version=1, selected='', profiles=[])
            validate(doc, self.identity)
            self.invalid = False
        except (ValueError, TypeError, KeyError, AttributeError, OSError, RecursionError, OperationError):
            self.invalid = True
            self.window.notice(_('The saved desk could not be read. The file is unchanged.'), True)
            return
        self.saved = doc
        self.discard()

    def discard(self, *_unused):
        if self.saved is None:
            return
        self.document = copy.deepcopy(self.saved)
        self.dirty = False
        self.select(self.active)

    def select(self, name):
        self.start_preview = False
        self.revision = None
        self.loading = True
        self.selector.remove_all()
        self.selector.append(LEGACY, _('Pair mode'))
        for p in self.document['profiles']:
            self.selector.append(p['name'], p['name'])
        self.selector.set_active_id(name)
        self.loading = False
        self.choice = name
        self.draft = selected(self.document, name)
        if self.draft:
            self.set_screens(self.draft['screens'])
        self.update(self.live)

    def choose(self, *_unused):
        if self.loading:
            return
        name = self.selector.get_active_id() or LEGACY
        if self.dirty and not self.window.confirm(_('Discard unsaved changes?'), _('Reloading discards unsaved edits in this window.'), _('Discard changes')):
            self.loading = True
            self.selector.set_active_id(self.choice)
            self.loading = False
            return
        self.document = copy.deepcopy(self.saved)
        self.dirty = False
        self.select(name if selected(self.document, name) else LEGACY)

    def set_screens(self, screens):
        self.canvas.screens = copy.deepcopy(screens)
        self.canvas.drag = None
        self.canvas.queue_draw()
        self.device.remove_all()
        groups = device_groups(screens)
        for key, items in groups.items():
            self.device.append(key, items[0]['label'])
        self.device.set_active_id(next(reversed(groups)))

    def focus(self, *_unused):
        key = self.device.get_active_id()
        if not key:
            return
        self.canvas.focus_id = key
        self.anchor.remove_all()
        for k, items in device_groups(self.canvas.screens).items():
            if k != key:
                self.anchor.append(k, items[0]['label'])
        self.anchor.set_active(0)
        try:
            for a, sa, b, sb, _line in seams(self.canvas.screens):
                if key in (a['id'], b['id']):
                    anchor, side = (b, sb) if a['id'] == key else (a, sa)
                    self.anchor.set_active_id(anchor['id'])
                    self.side.set_active_id(side)
                    break
        except ValueError:
            pass
        self.canvas.queue_draw()

    def move(self, *_unused):
        key, target = self.device.get_active_id(), self.anchor.get_active_id()
        groups = device_groups(self.canvas.screens)
        if key not in groups or target not in groups:
            return
        l, t, r, b = bounds(groups[key])
        x, y, x1, y1 = bounds(groups[target])
        cx, cy = (x+x1-l-r)/2, (y+y1-t-b)/2
        dx, dy = [(x-r, cy), (x1-l, cy), (cx, y-b), (cx, y1-t)][self.side.get_active()]
        moved = translated(self.canvas.screens, key, dx, dy)
        try:
            validate_map(moved)
        except ValueError:
            moved = reorder(self.canvas.screens, key, target, self.side.get_active_id())
        self.canvas.screens = moved
        self.changed()

    def changed(self, *_unused):
        self.device.set_active_id(self.canvas.focus_id)
        self.focus()
        if self.draft['screens'] == self.canvas.screens:
            return
        self.dirty = True
        self.draft['screens'] = copy.deepcopy(self.canvas.screens)
        self.update(self.live)

    def line_up(self, *_unused):
        groups = device_groups(self.canvas.screens)
        self.set_screens(arrange(sorted(groups.values(), key=lambda g: bounds(g)[0])))
        self.changed()

    def detect(self, *_unused):
        self.set_screens(fit_detected(self.canvas.screens, self.live['displays'], self.live['phones']))
        self.changed()

    def update(self, live):
        if live and not self.dirty and self.leader and not self.canvas.drag and live != self.live:
            try:
                raw = read_private(self.path)
                if raw and raw != self.raw:
                    updated = json.loads(raw)
                    validate(updated, self.identity)
                    if updated['selected'] == self.active and selected(updated, self.active)['screens'] == live['screens']:
                        self.raw, self.saved = raw, updated
                        self.document = copy.deepcopy(updated)
                        self.draft = selected(self.document, self.choice)
            except (ValueError, TypeError, OSError, KeyError, AttributeError, OperationError):
                pass
        if self.revision and not self.dirty and not live and self.live and self.choice == self.active:
            self.revision = None
        self.live = live
        current = self.choice == self.active
        self.network_label.set_text(self.network_message)
        self.network_row.set_visible(bool(current and self.choice and self.network_message))
        self.preview.set_visible(bool(self.window.recommended))
        self.preview.set_sensitive(not self.dirty and not self.window.busy)
        self.reconnect.set_visible(bool(self.window.recovery))
        self.reconnect.set_sensitive(not self.window.busy)
        original = not self.choice and current
        self.original.set_visible(original)
        self.box.set_visible(bool(self.choice))
        self.footer.set_visible(not original or self.dirty)
        blocked = (self.window.poll_data.get('unmanaged') or
                   (self.window.poll_data.get('status') or {}).get('reason') == 'config_changed')
        self.header.set_sensitive(not self.invalid and not self.window.busy and not blocked)
        self.edit_btn.set_visible(bool(self.choice))
        self.delete.set_visible(bool(self.choice) and not current)
        self.reset.set_sensitive(self.dirty or not current)
        self.refresh.set_visible(bool(self.leader and current and screens_changed(live)))
        self.auto.set_visible(bool(self.choice))
        start = self.can_start()
        self.apply.set_label(_('Save and start sharing') if self.start_preview and self.dirty and current else
                             _('Start sharing') if start else
                             _('Apply desk') if current else _('Switch and start sharing'))
        enabled = self.dirty or not current or start
        hint = _('Switching ends current control and starts the selected desk.') if not current else ''
        if self.choice:
            if current and live and not self.dirty and not self.canvas.drag:
                self.revision = (live['revision'], live['token'])
                if live['screens'] != self.canvas.screens:
                    self.set_screens(live['screens'])
            self.canvas.online = set(live['online']) if current and live else set()
            active = self.window.poll_data.get('service', {}).get('ActiveState') == 'active'
            self.canvas.desk_captions = (captions(self.canvas.screens, live, active, self.identity)
                                         if current else {s['id']: _('Preview') for s in self.canvas.screens})
            can_edit = bool(self.leader or (live and current and live.get('shared_edit')))
            self.auto.set_sensitive(can_edit)
            self.canvas.set_sensitive(can_edit and not self.window.busy)
            if self.dirty and self.revision and (not live or self.revision != (live['revision'], live['token'])):
                hint = _('Devices changed. Discard this preview and try again.')
                enabled = False
            self.position.set_sensitive(can_edit and not self.window.busy)
            self.canvas.queue_draw()
            if not can_edit:
                hint = _('This desk follows {host}.').format(host=self.window.paired_devices.get(self.draft['hub'], {}).get('name', _('Host computer')))
            elif current and not self.dirty:
                hint = _('Drag a device to any free screen edge.')
                if screens_changed(live):
                    hint = _('Screens changed. Use detected screens to update the layout.')
            try:
                validate_map(self.canvas.screens)
            except ValueError as exc:
                hint, enabled = str(exc), False
        self.hint.set_text(_('Sharing is paused') if start else hint)
        self.apply.set_sensitive(enabled and not self.window.busy and not self.invalid and not blocked)
        self.box.set_sensitive(not self.window.busy)
        self.footer.set_sensitive(not self.window.busy)

    def remove(self, *_unused):
        if not self.choice or self.choice == self.active:
            return
        if not self.window.confirm(_('Remove desk'), self.choice, _('Remove desk')):
            return
        self.document['profiles'].remove(self.draft)
        self.dirty = True
        self.select(self.active)
        self.commit()

    def can_start(self):
        data = self.window.poll_data
        return bool(self.choice and self.choice == self.active and not self.dirty
                    and not self.invalid and not data.get('unmanaged')
                    and data.get('service', {}).get('ActiveState') in ('inactive', 'failed')
                    and (data.get('status') or {}).get('reason') != 'config_changed')

    def commit(self, *_unused):
        win = self.window
        if win.busy or win.poll_data.get('unmanaged') or (win.poll_data.get('status') or {}).get('reason') == 'config_changed':
            return
        if self.can_start():
            win.toggle()
            return
        if win.layout_dirty or win.settings_dirty or win.phone.dirty:
            win.notice(_('Save or discard other edits first.'), True)
            return
        doc = copy.deepcopy(self.document)
        doc['selected'] = self.choice
        try:
            validate(doc, self.identity)
        except (ValueError, OperationError, TypeError, KeyError):
            win.notice(_('Check the desk devices and addresses.'), True)
            return
        current = self.choice == self.active
        start_preview = self.start_preview and self.dirty
        if (start_preview or not current) and not win.permissions_ready():
            win.navigate('preferences')
            win.notice(_('Allow access to the selected input devices first.'), True)
            return
        live, revision = self.live, self.revision
        model = win.model
        raw, path = self.raw, self.path
        positions = None
        if (current and self.draft and live and revision
                and dict(self.draft, screens=[]) == dict(selected(self.saved, self.choice), screens=[])
                and len(doc['profiles']) == len(self.saved['profiles'])):
            positions = ordered_positions(live['screens'], self.draft['screens'])
            if not self.leader and not positions:
                win.notice(_('Devices changed. Discard this preview and try again.'), True)
                return

        def save():
            if positions:
                model.rpc(dict(command='arrange_desk', revision=revision[0], expected=revision[1], positions=positions))
            else:
                if read_private(path) != raw:
                    raise OperationError('settings_conflict')
                running = model.service().get('ActiveState') == 'active'
                # Removing an inactive preset must leave the active desk running.
                metadata_only = current and selected(doc, self.active) == selected(self.saved, self.active)
                if not metadata_only:
                    model.set_running(False)
                try:
                    save_private(path, raw, doc)
                except (FileExistsError, OSError, ValueError) as exc:
                    raise OperationError('settings_conflict') from exc
                if not metadata_only and (running or not current or start_preview):
                    model.set_running(True)
            return model.load()
        def done(info):
            win.poll_generation += 1
            self.dirty = False
            self.live = None
            win.populate(info)
            win.notice(_('Desk saved.'))
        win.work(_('Applying desk…'), save, done)

    def stage(self, profile):
        doc = choices.accept_preview(self.saved, profile, self.identity, self.window.paired_devices)
        validate(doc, self.identity)
        if len(json.dumps(doc, ensure_ascii=False, indent=2).encode()) >= 65536:
            raise ValueError(_('Remove an unused desk first.'))
        self.document = doc
        self.dirty = doc != self.saved
        self.select(profile['name'])
        self.start_preview = self.window.poll_data.get('service', {}).get('ActiveState') in ('inactive', 'failed')
        self.update(self.live)
        self.window.navigate('layout')

    def pick_devices(self, *_unused):
        win = self.window
        if self.dirty or not self.saved or self.invalid:
            win.notice(_('Save or discard other edits first.'), True)
            return
        cfg = win.info['config']
        me = self.identity
        try:
            phone = json.loads(read_private(self.path.with_name('phone-device.json')) or b'{}')
            pcs, phones, shapes = choices.catalogue(self.saved, me, phone)
        except (OSError, AttributeError, TypeError, ValueError, OperationError):
            pcs, phones, shapes = choices.catalogue(self.saved, me)
        live = (self.live or {}).get('displays', {})
        try:
            pcs[me] = group(me, cfg['identity']['name'], win.info['outputs'])
        except (ValueError, KeyError):
            if me not in pcs:
                win.notice(_('Choose a display first.'), True)
                return
        for key, peer in win.paired_devices.items():
            if live.get(key):
                pcs[key] = group(key, peer['name'], live[key])
            elif key not in pcs:
                pcs[key] = group(key, peer['name'], {'eDP-1': dict(x=0, y=0, width=1920, height=1200)})
        dialog = Gtk.Dialog(title=_('Choose devices'), transient_for=win, modal=True)
        dialog.get_style_context().add_class('niri-bridge')
        dialog.set_default_size(520, -1)
        dialog.add_button(_('Cancel'), Gtk.ResponseType.CANCEL)
        preview = dialog.add_button(_('Preview'), Gtk.ResponseType.OK)
        preview.get_style_context().add_class('suggested-action')
        area = dialog.get_content_area()
        area.set_spacing(14)
        area.set_border_width(18)
        title = Gtk.Label(label=_('Host · {name}').format(name=cfg['identity']['name']), xalign=0)
        title.get_style_context().add_class('section-title')
        area.pack_start(title, False, False, 0)
        checks = {}
        listing = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
        status = Gtk.Label(xalign=0, wrap=True, max_width_chars=45)
        status.get_style_context().add_class('muted')

        def counts(*_args):
            selected_keys = [k for k, c in checks.items() if c.get_active()]
            computers = 1 + sum(k in pcs for k in selected_keys)
            receivers = sum(k in phones for k in selected_keys)
            preview.set_sensitive(bool(selected_keys))
            status.set_text(_('Computers {pcs}  ·  Android {mobile}').format(pcs=computers, mobile=receivers)
                            if selected_keys else _('Select another computer, phone or tablet.'))

        def pick(kind):
            current = {key for key, check in checks.items() if check.get_active()}
            if kind == 'pc':
                wanted = (current & set(pcs)) or (set((self.draft or {}).get('members', [])) - {me}) or set(win.paired_devices)
            elif kind == 'android':
                wanted = (current & set(phones)) or set(phones)
            else:
                wanted = set(checks)
            for key, check in checks.items():
                check.set_active(key in wanted)
            counts()

        def populate(selected_keys):
            for child in listing.get_children():
                listing.remove(child)
            checks.clear()
            for key in [*win.paired_devices, *phones]:
                if key == me:
                    continue
                display = (pcs if key in pcs else shapes)[key][0]
                name = win.paired_devices[key]['name'] if key in pcs else display['label']
                check = Gtk.CheckButton(label=f"{name}  ·  {choices.device_type(display)}")
                check.get_child().set_line_wrap(True)
                check.get_child().set_max_width_chars(42)
                check.set_active(key in selected_keys)
                check.connect('toggled', counts)
                checks[key] = check
                listing.pack_start(check, False, False, 0)
            listing.show_all()
            counts()

        def add(_button, android_only=False):
            before = set(phones)
            checked = {key for key, c in checks.items() if c.get_active()}
            add_mobile(dialog, phones, shapes)
            added = set(phones) - before
            populate(added if android_only and added else checked | added)

        only_pc = action(_('Computers only'), lambda *_: pick('pc'))
        only_pc.set_sensitive(bool(win.paired_devices))
        area.pack_start(row(only_pc, action(_('This computer + Android'), lambda *_: pick('android') if phones else add(None, android_only=True)),
                            action(_('All devices'), lambda *_: pick('all'))), False, False, 0)
        scroll = Gtk.ScrolledWindow()
        scroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
        scroll.set_propagate_natural_height(True)
        scroll.set_max_content_height(285)
        scroll.add(listing)
        area.pack_start(scroll, True, True, 0)
        area.pack_start(row(action(_('Add phone or tablet'), add),
                            action(_('Advanced setup'), lambda *_: dialog.response(Gtk.ResponseType.APPLY))),
                        False, False, 0)
        area.pack_start(status, False, False, 0)
        populate(set())
        dialog.show_all()
        while True:
            answer = dialog.run()
            if answer == Gtk.ResponseType.APPLY:
                dialog.destroy()
                self.edit(True)
                return
            if answer != Gtk.ResponseType.OK:
                break
            try:
                chosen = {k for k, check in checks.items() if check.get_active()} | {me}
                self.stage(choices.propose(self.saved, me, chosen, win.paired_devices,
                                           pcs, phones, shapes, arrange, validate_map, detected=set(live) | {me}))
                break
            except (OperationError, ValueError, KeyError) as exc:
                status.set_text(str(exc) if str(exc) and not isinstance(exc, KeyError)
                                else _('Check the desk devices and addresses.'))
        dialog.destroy()

    def join_desk(self, *_unused, check_address=False):
        win = self.window
        if self.dirty or self.invalid or not self.saved:
            win.notice(_('Save or discard other edits first.'), True)
            return
        if not win.paired_devices:
            win.navigate('pair')
            win.notice(_('Import the other computer\'s pairing file first.'))
            return
        dialog = Gtk.Dialog(title=_('Join a desk'), transient_for=win, modal=True)
        dialog.get_style_context().add_class('niri-bridge')
        dialog.set_default_size(450, -1)
        dialog.add_buttons(_('Cancel'), Gtk.ResponseType.CANCEL, _('Preview'), Gtk.ResponseType.OK)
        dialog.get_widget_for_response(Gtk.ResponseType.OK).get_style_context().add_class('suggested-action')
        area = dialog.get_content_area()
        area.set_spacing(12)
        area.set_border_width(18)
        host = combo(_('Host computer'))
        host.set_hexpand(True)
        for key, computer in win.paired_devices.items():
            host.append(key, computer['name'])
        address = entry('', _('Host LAN address'))
        port = Gtk.SpinButton.new_with_range(1024, 65535, 1)
        port.get_accessible().set_name(_('TCP port'))
        source = selected(self.saved, self.active) if check_address else self.draft
        preferred = source if source and source['hub'] != self.identity else None
        if win.recommended and self.choice == self.active:
            preferred = selected(self.saved, win.recommended)
        known = host_addresses(self.saved['profiles'], self.identity, preferred)
        candidates = set(known) & win.paired_devices.keys()
        if not candidates and self.draft:
            candidates = set(self.draft['members']) & win.paired_devices.keys()
        if not candidates:
            candidates = set(win.paired_devices)
        preview = dialog.get_widget_for_response(Gtk.ResponseType.OK)
        def changed(*_args):
            addr, number = known.get(host.get_active_id(), ('', 42420))
            address.set_text(addr)
            port.set_value(number)
            preview.set_sensitive(host.get_active_id() in win.paired_devices)
        host.connect('changed', changed)
        if preferred and preferred['hub'] in candidates:
            host.set_active_id(preferred['hub'])
        elif len(candidates) == 1:
            host.set_active_id(next(iter(candidates)))
        else:
            host.prepend('', _('Choose the computer hosting the desk'))
            host.set_active(0)
        area.pack_start(row(_('Host computer'), host), False, False, 0)
        advanced = Gtk.Expander(label=_('Connection settings'))
        advanced.set_expanded(check_address)
        advanced.add(row(address, _('TCP port'), port))
        area.pack_start(advanced, False, False, 0)
        warning = Gtk.Label(xalign=0, wrap=True, max_width_chars=46)
        warning.set_text(_('Start sharing on the host first. Joining requires a preview.'))
        area.pack_start(warning, False, False, 0)
        dialog.show_all()
        while dialog.run() == Gtk.ResponseType.OK:
            key = host.get_active_id()
            if key not in win.paired_devices:
                break
            try:
                ip = lan_peer_address(address.get_text()) if address.get_text().strip() else ''
            except OperationError as exc:
                warning.set_text(str(exc))
                continue
            self.preview_host(key, ip, port.get_value_as_int())
            break
        dialog.destroy()

    def preview_host(self, key, ip, number):
        win = self.window
        if self.dirty or self.invalid or win.busy or key not in win.paired_devices:
            return
        host = win.paired_devices[key]['name']
        config = win.model.config
        def show(result):
            profile, local = result
            if local:
                win.notice(_('Could not read the desk on {host}. Check that it invited this computer and is sharing. This computer’s LAN address is {address}.').format(
                    host=host, address=local), True)
                return
            try:
                if (self.dirty or config != win.model.config or key not in win.paired_devices
                        or profile['hub'] != key or profile['android']):
                    raise ValueError
                self.stage(profile)
                win.notice_revealer.set_reveal_child(False)
            except (KeyError, ValueError, TypeError, OperationError) as exc:
                win.notice(str(exc) if isinstance(exc, (ValueError, OperationError)) and str(exc)
                           else _('Check the desk devices and addresses.'), True)
        def load():
            try:
                return win.model.manage('preview-desk', '--config', config, '--hub', key,
                                        '--address', ip, '--port', number), None
            except OperationError as exc:
                if exc.code == 'desk_preview_failed' and ip:
                    local = local_for_host(ip, local_networks())
                    if local:
                        return None, local
                raise
        win.work(_('Reading the host’s desk…'), load, show)

    def edit(self, new):
        win = self.window
        config = win.info['config']
        local = self.identity
        if not local:
            return
        if new and self.dirty:
            win.notice(_('Save or discard other edits first.'), True)
            return
        old = None if new else self.draft
        groups = device_groups(copy.deepcopy(self.canvas.screens)) if old else {}
        mobiles = copy.deepcopy(old['android']) if old else {}
        dialog = Gtk.Dialog(title=_('New desk') if new else _('Desk devices'), transient_for=win, modal=True)
        dialog.add_buttons(_('Cancel'), Gtk.ResponseType.CANCEL, _('Preview'), Gtk.ResponseType.OK)
        dialog.get_widget_for_response(Gtk.ResponseType.OK).get_style_context().add_class('suggested-action')
        area = dialog.get_content_area()
        area.set_border_width(18)
        area.set_spacing(12)
        name = entry(old['name'] if old else '', _('Desk name'))
        host = combo(_('Host computer'))
        host.set_hexpand(True)
        host.append(local, config['identity']['name'] + ' · ' + _('This computer'))
        checks = {}
        computers = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
        for key, peer in win.paired_devices.items():
            title = peer['name'] + ' · ' + key[:8]
            host.append(key, title)
            check = Gtk.CheckButton(label=title)
            check.set_active(key in groups if old else peer.get('active', False))
            checks[key] = check
            computers.pack_start(check, False, False, 0)
        host.set_active_id(old['hub'] if old else local)
        ip, port = split_endpoint((old or config['settings']['connection'])['address'])
        known = host_addresses(self.document['profiles'], local, old)
        active = config.get('peer') or {}
        if ip != '0.0.0.0' and active.get('fingerprint') and not old:
            known.setdefault(active['fingerprint'], (ip, port))
        address = entry(ip if ip != '0.0.0.0' else '', _('Host LAN address'))
        port_field = Gtk.SpinButton.new_with_range(1024, 65535, 1)
        port_field.set_value(port)
        port_field.get_accessible().set_name(_('TCP port'))
        allow = Gtk.CheckButton(label=_('Let these computers rearrange the desk'))
        allow.set_active(bool(old and old.get('shared_edit')))
        phones = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
        listed = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
        phones.pack_start(listed, False, False, 0)

        def change_mobile(key=None):
            add_mobile(dialog, mobiles, groups, key)
            fill_phones()

        def forget(key):
            mobiles.pop(key)
            groups.pop(key)
            fill_phones()

        def fill_phones():
            for widget in listed.get_children():
                listed.remove(widget)
            for key, settings in mobiles.items():
                item = Gtk.Label(label=groups[key][0]['label']+' · '+settings['address'], xalign=0)
                item.set_hexpand(True)
                listed.pack_start(row(item, action(_('Edit'), lambda _, k=key: change_mobile(k)),
                                      action(_('Remove'), lambda _, k=key: forget(k))), False, False, 0)
            listed.show_all()

        def reuse(*_args):
            try:
                saved = json.loads(read_private(self.path.with_name('phone-device.json')) or b'{}')
                ip, fp = phone_peer(saved['lan'], saved['fingerprint'])
                key = 'm-'+fp[:32]
                if key not in mobiles:
                    mobiles[key] = dict(address=ip, pin=fp, native_buttons=False)
                    groups[key] = [dict(id=key, label=_('Phone'), output='Android', x=0, y=0, width=354, height=780)]
                    fill_phones()
            except (ValueError, KeyError, OSError, OperationError, TypeError):
                change_mobile()

        phones.pack_start(row(action(_('Use paired phone'), reuse), action(_('Add phone or tablet'), lambda *_unused: change_mobile())), False, False, 0)
        fill_phones()
        error = Gtk.Label(xalign=0)
        error.set_line_wrap(True)
        error.set_max_width_chars(50)
        area.pack_start(row(_('Desk name'), name), False, False, 0)
        area.pack_start(row(_('Host computer'), host), False, False, 0)
        connection = Gtk.Expander(label=_('Connection settings'))
        connection.add(row(address, _('TCP port'), port_field))
        area.pack_start(connection, False, False, 0)
        area.pack_start(Gtk.Label(label=_('Computers allowed to share input'), xalign=0), False, False, 0)
        items = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
        items.pack_start(computers, False, False, 0)
        items.pack_start(phones, False, False, 0)
        scroll = Gtk.ScrolledWindow()
        scroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
        scroll.set_propagate_natural_height(True)
        scroll.set_max_content_height(305)
        scroll.add(items)
        area.pack_start(scroll, True, True, 0)
        area.pack_start(allow, False, False, 0)
        area.pack_start(error, False, False, 0)

        previous = None
        def role(*_args):
            nonlocal previous
            leader = host.get_active_id()
            if previous:
                known[previous] = address.get_text(), port_field.get_value_as_int()
            previous = leader
            saved_ip, saved_port = known.get(leader, ('', 42420))
            address.set_text(saved_ip if leader != local else '')
            port_field.set_value(saved_port)
            connection.set_expanded(leader != local and not address.get_text())
            address.set_visible(leader != local)
            phones.set_visible(leader == local)
            allow.set_visible(leader == local)
            for key, check in checks.items():
                if key == leader:
                    check.set_active(True)
                check.set_sensitive(key != leader)
        host.connect('changed', role)
        dialog.show_all()
        role()
        while dialog.run() == Gtk.ResponseType.OK:
            try:
                leader = host.get_active_id()
                title = name.get_text().strip()
                if not title or len(title.encode()) > 128 or (selected(self.document, title) not in (None, old)):
                    raise ValueError(_('Choose a unique desk name.'))
                addr = '0.0.0.0' if local == leader else lan_peer_address(address.get_text())
                members = [local] + [key for key, check in checks.items() if check.get_active()]
                displays = (self.live or {}).get('displays', {})
                parts = {local: group(local, config['identity']['name'], win.info['outputs'])}
                for key in members[1:]:
                    peer = win.paired_devices[key]
                    outputs = displays.get(key)
                    if not outputs and peer.get('active'):
                        outputs = ((win.poll_data.get('status') or {}).get('peer') or {}).get('outputs')
                    if outputs:
                        parts[key] = group(key, peer['name'], outputs)
                    elif key in groups:
                        parts[key] = groups[key]
                    else:
                        parts[key] = group(key, peer['name'], {'eDP-1': dict(x=0, y=0, width=1920, height=1200)})
                bindings = mobiles if local == leader else {}
                if old and old['hub'] == leader and leader != local:
                    parts.update({k: v for k, v in groups.items() if k.startswith('m-')})
                parts.update({k: groups[k] for k in bindings})
                order = list(dict.fromkeys([k for k in groups if k in parts] + list(parts))) if old else list(parts)
                screens = arrange([parts[k] for k in order])
                if old and set(order) == set(device_groups(self.canvas.screens)) == set(groups) and all(
                        [(s['width'], s['height'], s['output']) for s in parts[k]] ==
                        [(s['width'], s['height'], s['output']) for s in device_groups(self.canvas.screens)[k]] for k in parts):
                    screens = [dict(s, label=parts[s['id']][0]['label']) for s in self.canvas.screens]
                validate_map(screens)
                profile = dict(name=title, hub=leader, members=sorted(members), screens=screens, android=bindings,
                               shared_edit=leader == local and allow.get_active(), address=f'{addr}:{port_field.get_value_as_int()}')
                if len(self.document['profiles']) >= 32 and not old:
                    raise ValueError(_('Remove an unused desk first.'))
                if old:
                    self.document['profiles'][self.document['profiles'].index(old)] = profile
                else:
                    self.document['profiles'].append(profile)
                self.dirty = True
                self.select(title)
                break
            except (KeyError, ValueError, OperationError) as exc:
                if isinstance(exc, OperationError):
                    connection.set_expanded(True)
                error.set_text(str(exc) if not isinstance(exc, KeyError) else _('Check the desk devices and addresses.'))
        dialog.destroy()
