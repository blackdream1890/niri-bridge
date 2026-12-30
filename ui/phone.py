# SPDX-License-Identifier: GPL-3.0-or-later
"""Android phone entry points, kept separate from the paired-desktop transaction."""
import copy
import fcntl
import json
import os
from pathlib import Path
import re
import stat
import tempfile
import textwrap
import gi
gi.require_version('Gtk', '3.0')
from gi.repository import Gtk, Pango
from canvas import BOUNDARY_NAMES, LayoutDraft, ScreenCanvas
from i18n import _, N_
from model import OperationError, phone_peer


STATUS = {
    'disabled': N_("Phone sharing is off"),
    'offline': N_("Phone offline"),
    'ready': N_("Phone ready"),
    'active': N_("Controlling the phone"),
    'locked': N_("Phone sharing paused while locked"),
    'conflict': N_("Phone entry conflicts with another screen"),
    'unpaired': N_("Phone not verified"),
    'pairing': N_("Confirm on the phone"),
    'accessibility': N_("Accessibility required"),
    'hid_unavailable': N_("USB input unavailable"),
}


def default_profile(name, local):
    outputs = local.get('outputs', {})
    output = next(iter(outputs), '')
    side, start, end = 'bottom', .70, .85
    for key in ('bottom', 'right', 'left', 'top'):
        free = LayoutDraft.free_ranges(local, output, key)
        if free:
            left, right = max(free, key=lambda span: span[1] - span[0])
            side = key
            start = max(left, min(start, right - .15))
            end = min(right, start + .15)
            break
    return dict(name=name, mode='usb', allow_peer=False, peer_fingerprint='', output=output,
                edge=side, start=round(start, 6), end=round(end, 6), width=360, height=780,
                native_buttons=False)


def fingerprint(peer):
    value = (peer or {}).get('fingerprint', '').replace(':', '').lower()
    return value if re.fullmatch('[0-9a-f]{64}', value) else ''


def grouped(value):
    return '\n'.join(' '.join(textwrap.wrap(line, 8)) for line in textwrap.wrap(value, 32))


def overlap(profile, local):
    return LayoutDraft.overlaps(local, {'output': profile['output'], 'boundary': profile})


def oriented(profile, status):
    """Apply live orientation only. Never scale the canvas to the phone's physical pixels."""
    if not profile:
        return None
    w, h = status.get('width'), status.get('height')
    if type(w) is int and type(h) is int and w > 0 and h > 0 and (w > h) != (profile['width'] > profile['height']):
        return dict(profile, width=profile['height'], height=profile['width'])
    return profile


def validate(document):
    """Reject an unreadable or incompatible document rather than replacing it on save."""
    if (not isinstance(document, dict) or set(document) != {'version', 'enabled', 'selected', 'profiles'}
            or type(document['version']) is not int or document['version'] != 1
            or not isinstance(document.get('enabled'), bool)
            or not isinstance(document.get('profiles'), list) or not 1 <= len(document['profiles']) <= 64):
        raise ValueError
    names = set()
    for p in document['profiles']:
        if (not isinstance(p, dict) or p.keys() - {'name', 'mode', 'allow_peer', 'peer_fingerprint',
                                                  'output', 'edge', 'start', 'end', 'width', 'height', 'native_buttons'}
                or not isinstance(p.get('name'), str) or not p['name'].strip()
                or p['name'] in names or p.get('edge') not in BOUNDARY_NAMES
                or p.get('mode') not in ('usb', 'relay') or not isinstance(p.get('allow_peer'), bool)
                or not isinstance(p.get('native_buttons', False), bool)
                or not isinstance(p.get('peer_fingerprint'), str) or not isinstance(p.get('output'), str)
                or not p['output'] or len(p['output'].encode()) > 128
                or any(type(p.get(k)) not in (float, int) for k in ('start', 'end', 'width', 'height'))
                or not 0 <= p['start'] < p['end'] <= 1
                or not all(64 <= p[k] <= 8192 for k in ('width', 'height'))):
            raise ValueError
        names.add(p['name'])
    if document.get('selected') not in names:
        raise ValueError


def read_private(path):
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError:
        return None
    with os.fdopen(fd, 'rb') as f:
        info = os.fstat(fd)
        if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid()
                or info.st_mode & 0o077 or info.st_size > 65536):
            raise ValueError
        return f.read(65537)


def save_document(path, expected, document):
    validate(document)
    return save_private(path, expected, document)


def save_private(path, expected, document):
    data = (json.dumps(document, ensure_ascii=False, indent=2, allow_nan=False) + '\n').encode()
    if len(data) > 65536:
        raise ValueError
    directory = os.open(path.parent, os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        fcntl.flock(directory, fcntl.LOCK_EX | fcntl.LOCK_NB)
        if read_private(path) != expected:
            raise FileExistsError
        with tempfile.NamedTemporaryFile(dir=path.parent, prefix='.phone-', delete=False) as f:
            tmp = Path(f.name)
            try:
                f.write(data)
                f.flush()
                os.fsync(f.fileno())
                tmp.replace(path)
                os.fsync(directory)
            finally:
                tmp.unlink(missing_ok=True)
    finally:
        os.close(directory)
    return data


def combo(name):
    widget = Gtk.ComboBoxText()
    widget.get_accessible().set_name(name)
    for cell in widget.get_cells():
        cell.set_property('ellipsize', Pango.EllipsizeMode.END)
        cell.set_property('max-width-chars', 24)
    return widget


def row(*widgets):
    container = Gtk.Box(spacing=10)
    for widget in widgets:
        if isinstance(widget, str):
            widget = Gtk.Label(label=widget, xalign=0)
        container.pack_start(widget, widget.get_hexpand(), True, 0)
    return container


class PhonePage:
    def __init__(self, window, page):
        self.window = window
        self.local = {'outputs': {}, 'edges': []}
        self.peer = None
        self.dirty = self.loading = self.invalid = False
        self.document = self.saved = self.revision = self.observed = None
        self.profiles = combo(_('Phone layout'))
        self.profiles.set_hexpand(True)
        self.profiles.connect('changed', self.select)
        self.add = Gtk.Button(label=_('New layout'))
        self.add.connect('clicked', self.add_profile)
        self.remove = Gtk.Button(label=_('Remove layout'))
        self.remove.connect('clicked', self.remove_profile)
        self.enabled = Gtk.Switch(valign=Gtk.Align.CENTER)
        self.enabled.get_accessible().set_name(_('Enable phone sharing'))
        self.enabled.connect('notify::active', self.changed)
        page.pack_start(row(self.profiles, self.add, self.remove, _('Enable phone sharing'), self.enabled), False, False, 0)
        self.canvas = ScreenCanvas(phone_editable=True)
        self.canvas.set_size_request(360, 250)
        self.canvas.connect('layout-changed', self.dropped)
        page.pack_start(self.canvas, True, True, 0)
        self.output = combo(_('Display for sharing'))
        self.output.set_hexpand(True)
        self.side = combo(_('Entry edge'))
        for key, label in BOUNDARY_NAMES.items():
            self.side.append(key, _(label))
        self.mode = combo(_('Phone connection'))
        self.mode.append('usb', _('Direct connection'))
        self.mode.append('relay', _('Via paired computer'))
        self.mode.set_hexpand(True)
        self.mode.connect('changed', self.route_changed)
        self.output.connect('changed', self.changed)
        self.side.connect('changed', self.changed)
        self.spins = {}
        for key, name in [('start', _('From')), ('end', _('to')), ('width', _('Phone width')), ('height', _('Phone height'))]:
            is_pct = key in ('start', 'end')
            spin = Gtk.SpinButton.new_with_range(0, 100, 1) if is_pct else Gtk.SpinButton.new_with_range(64, 8192, 10)
            spin.set_digits(1 if is_pct else 0)
            spin.set_numeric(True)
            spin.set_width_chars(5)
            spin.get_accessible().set_name(name)
            spin.connect('value-changed', self.changed)
            self.spins[key] = spin
        self.allow = Gtk.CheckButton()
        self.allow.connect('toggled', self.changed)
        self.native = Gtk.CheckButton(label=_('Native USB mouse buttons'))
        self.native.set_tooltip_text(_('In USB mode, keep Android mouse buttons instead of mapping right click to Back, middle click to Home and side buttons to navigation.'))
        self.native.connect('toggled', self.changed)
        self.pair = Gtk.Button(label=_('Pair phone'))
        self.pair.connect('clicked', self.pair_phone)
        self.pair.set_no_show_all(True)
        self.status = Gtk.Label(xalign=0)
        self.status.get_style_context().add_class('section-title')
        self.status.set_line_wrap(True)
        self.hint = Gtk.Label(xalign=0, wrap=True)
        self.hint.get_style_context().add_class('muted')
        self.save = Gtk.Button(label=_('Save phone layout'))
        self.save.get_style_context().add_class('suggested-action')
        self.save.connect('clicked', self.save_layout)
        self.reset = Gtk.Button(label=_('Discard changes'))
        self.reset.connect('clicked', lambda *_: self.load())
        actions = row(self.reset, self.save)
        actions.set_halign(Gtk.Align.END)
        # Keep the actionable controls together on smaller laptop displays.
        form = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=10)
        form.pack_start(row(self.output, self.side, _('From'), self.spins['start'], '%', _('to'), self.spins['end'], '%'), False, False, 0)
        form.pack_start(row(_('Canvas size'), self.spins['width'], '×', self.spins['height'], self.mode, self.pair), False, False, 0)
        self.allow.set_hexpand(True)
        form.pack_start(row(self.allow, self.native), False, False, 0)
        form.pack_start(self.hint, False, False, 0)
        self.status.set_hexpand(True)
        form.pack_start(row(self.status, actions), False, False, 0)
        page.pack_start(form, False, False, 0)
        self.form = form

    @property
    def path(self):
        return self.window.model.config.with_name('phone.json')

    @property
    def current(self):
        return next(p for p in self.document['profiles'] if p['name'] == self.document['selected'])

    @property
    def active(self):
        if self.saved and self.saved['enabled']:
            return next(p for p in self.saved['profiles'] if p['name'] == self.saved['selected'])
        return None

    def load(self, *, polling=False):
        if polling and (self.loading or self.canvas.drag):
            return
        raw = None
        invalid = False
        try:
            raw = read_private(self.path)
            if polling and raw == self.observed and self.document and not self.invalid:
                return
            doc = None
            if raw is not None:
                doc = json.loads(raw)
                validate(doc)
        except (ValueError, TypeError, OSError, RecursionError):
            invalid = True
            doc = None
        # The overview and connections always describe the saved layout. A
        # draft keeps its own revision for the optimistic check during save.
        self.observed = raw
        self.saved = doc
        if polling and self.dirty:
            return
        self.dirty, self.invalid, self.revision = False, invalid, raw
        self.document = copy.deepcopy(doc)
        if doc is None:
            name = _('Default layout')
            self.document = dict(version=1, enabled=False, selected=name, profiles=[default_profile(name, self.local)])
            self.saved = copy.deepcopy(self.document)
        self.populate()
        self.update()

    def editing_state(self):
        if self.dirty:
            return copy.deepcopy((self.document, self.revision))

    def restore(self, state):
        if state:
            self.document, self.revision = state
            self.dirty = True
            self.populate()
            self.update()

    def set_desktops(self, local, peer, peer_name, certificate):
        self.peer = certificate
        self.local = local or {'outputs': {}, 'edges': []}
        self.canvas.set_desktops(local, peer, peer_name)
        if self.document:
            self.populate()

    def populate(self):
        self.loading = True
        p = self.current
        self.profiles.remove_all()
        for profile in self.document['profiles']:
            self.profiles.append(profile['name'], profile['name'])
        self.profiles.set_active_id(p['name'])
        self.output.remove_all()
        for name in self.local['outputs']:
            self.output.append(name, name)
        if p['output'] and p['output'] not in self.local['outputs']:
            self.output.append(p['output'], _('{output} (unavailable)').format(output=p['output']))
        self.output.set_active_id(p['output'])
        self.side.set_active_id(p['edge'])
        self.enabled.set_active(self.document['enabled'])
        for key, spin in self.spins.items():
            spin.set_value(p[key] * (100 if key in ('start', 'end') else 1))
        self.mode.set_active_id(p['mode'])
        self.native.set_active(p.get('native_buttons', False))
        bound = fingerprint({'fingerprint': p['peer_fingerprint']})
        self.allow.set_active(bool(bound and bound == fingerprint(self.peer) and (p['allow_peer'] or p['mode'] == 'relay')))
        self.refresh_route()
        self.loading = False
        self.preview()

    def preview(self):
        status = self.window.poll_data.get('phone_status', {})
        peer_entry = status.get('peer_entry') if self.active else None
        if not self.canvas.drag:
            self.canvas.set_phone(oriented(self.current, status), peer_entry)
        for widget in (self.window.overview_canvas, self.window.editor):
            widget.set_phone(oriented(self.active, status), peer_entry)

    def refresh_route(self):
        direct = self.mode.get_active_id() == 'usb'
        self.pair.set_visible(direct)
        self.allow.set_sensitive(bool(fingerprint(self.peer)))
        if self.peer:
            target = self.peer['name'] + ' · ' + fingerprint(self.peer)[:12]
            label = (_('Allow {computer} to control this phone') if direct else _('Control the phone connected to {computer}'))
            self.allow.set_label(label.format(computer=target))
            self.allow.get_child().set_ellipsize(Pango.EllipsizeMode.END)
            self.allow.set_tooltip_text(self.peer['fingerprint'])
        else:
            self.allow.set_label(_('Pair a computer before enabling phone relay.'))
            self.allow.set_tooltip_text(None)

    def route_changed(self, *_args):
        if not self.loading:
            self.loading = True
            self.allow.set_active(False)
            self.refresh_route()
            self.loading = False
            self.changed()

    def changed(self, *_args):
        if self.loading or not self.document:
            return
        p = self.current
        mode = self.mode.get_active_id()
        p.update(mode=mode, output=self.output.get_active_id() or '', edge=self.side.get_active_id(),
                 allow_peer=mode == 'usb' and self.allow.get_active(),
                 native_buttons=self.native.get_active(),
                 peer_fingerprint=fingerprint(self.peer) if self.allow.get_active() else '')
        for key, spin in self.spins.items():
            p[key] = round(spin.get_value() / 100, 6) if key in ('start', 'end') else spin.get_value_as_int()
        self.document['enabled'] = self.enabled.get_active()
        self.dirty = self.document != self.saved
        self.update()

    def dropped(self, *_args):
        self.current.update({k: self.canvas.phone[k] for k in ('output', 'edge', 'start', 'end')})
        self.populate()
        self.changed()

    def select(self, *_args):
        if not self.loading and self.profiles.get_active_id():
            self.document['selected'] = self.profiles.get_active_id()
            self.populate()
            self.dirty = self.document != self.saved
            self.update()

    def add_profile(self, *_args):
        dialog = Gtk.Dialog(title=_('New layout'), transient_for=self.window, modal=True)
        dialog.add_button(_('Cancel'), Gtk.ResponseType.CANCEL)
        dialog.add_button(_('Create'), Gtk.ResponseType.ACCEPT)
        entry = Gtk.Entry(placeholder_text=_('Layout name'), max_length=32, activates_default=True)
        entry.get_accessible().set_name(_('Layout name'))
        entry.set_margin_start(18)
        entry.set_margin_end(18)
        entry.set_margin_top(14)
        entry.set_margin_bottom(14)
        dialog.get_content_area().add(entry)
        dialog.set_default_response(Gtk.ResponseType.ACCEPT)
        dialog.show_all()
        result = dialog.run()
        name = entry.get_text().strip()
        dialog.destroy()
        if result != Gtk.ResponseType.ACCEPT:
            return
        if not name or name in {p['name'] for p in self.document['profiles']}:
            self.window.notice(_('Choose a unique layout name.'), True)
            return
        self.document['profiles'].append(default_profile(name, self.local))
        self.document['selected'] = name
        self.populate()
        self.changed()

    def remove_profile(self, *_args):
        profiles = self.document['profiles']
        if len(profiles) <= 1 or not self.window.confirm(_('Remove this layout?'), self.current['name'], _('Remove layout')):
            return
        profiles.remove(self.current)
        self.document['selected'] = profiles[0]['name']
        self.populate()
        self.changed()

    def error(self):
        if self.invalid:
            return _('Cannot read the phone layouts. Check the file and its permissions, then reload.')
        if not self.document:
            return None
        try:
            validate(self.document)
        except (TypeError, ValueError):
            return _('Enter a valid phone entry range.')
        if not self.document['enabled']:
            return None
        p = self.current
        if p['mode'] == 'relay' or p['allow_peer']:
            if not self.allow.get_active() or not fingerprint(self.peer):
                return _('Confirm which paired computer can relay phone input.')
        if p['output'] not in self.local['outputs']:
            return _('Select an available display.')
        extent = self.local['outputs'][p['output']]['width' if p['edge'] in ('top', 'bottom') else 'height']
        if not 0 <= p['start'] < p['end'] <= 1 or (p['end'] - p['start']) * extent < 1:
            return _('Enter a valid phone entry range.')
        if overlap(p, self.local):
            return _('This range is in use. Move the phone to a free edge or change the range.')
        return None

    def update(self):
        if not self.document:
            return
        window = self.window
        poll = window.poll_data
        blocked = bool(window.busy or poll.get('unmanaged') or (poll.get('status') or {}).get('configuring')
                       or (poll.get('status') or {}).get('reason') == 'config_changed')
        for widget in (self.profiles, self.enabled, self.canvas, self.form):
            widget.set_sensitive(not blocked and not self.invalid)
        self.remove.set_sensitive(not blocked and not self.invalid and len(self.document['profiles']) > 1)
        self.add.set_sensitive(not blocked and not self.invalid and len(self.document['profiles']) < 64)
        error = self.error()
        self.save.set_sensitive(not blocked and self.dirty and not error)
        self.reset.set_sensitive(self.dirty)
        state = poll.get('phone_status', {}).get('status', 'offline') if self.active else 'disabled'
        self.status.set_text(_(STATUS.get(state, STATUS['offline'])))
        hint = error
        if not hint and self.active and poll.get('service', {}).get('ActiveState') != 'active':
            hint = _('Start sharing from Overview to activate this layout.')
        if not hint and state == 'pairing':
            config = (window.info or {}).get('config') or {}
            if self.active['mode'] == 'relay':
                hint = _('Verify the USB or LAN host computer on the phone.')
            else:
                hint = _('Verify this computer on the phone') + '\n' + grouped(fingerprint(config.get('identity')))
        elif not hint and state == 'accessibility':
            hint = _('Allow accessibility on the phone, then start LAN sharing in NiriBridge.')
        elif not hint and state == 'hid_unavailable':
            hint = _('Pair over the local network or use the USB compatibility option.')
        elif not hint and state == 'unpaired':
            hint = (_('Check that the paired computer allows phone relay.') if self.active['mode'] == 'relay'
                    else _('The phone is unpaired or its identity changed. Verify it before pairing again.'))
        self.hint.set_text(hint or '')
        self.hint.set_visible(bool(hint))
        self.preview()

    def save_layout(self, *_args):
        if self.error() or not self.dirty or not self.save.is_sensitive():
            return
        data = copy.deepcopy(self.document)
        grant = ('allow_peer', 'mode', 'peer_fingerprint')
        if (data['enabled'] and (self.current['allow_peer'] or self.current['mode'] == 'relay')
                and (not self.active or any(self.active[k] != self.current[k] for k in grant))):
            if not self.window.confirm(_('Allow phone relay?'),
                    _('Keyboard and pointer input can pass through {computer}. Check its certificate before continuing.').format(computer=self.peer['name'])
                    + '\n\n' + self.peer['fingerprint'], _('Allow and save')):
                return
        try:
            revision = save_document(self.path, self.revision, data)
        except FileExistsError:
            self.window.notice(_('Phone settings changed elsewhere. Reload before saving.'), True)
            return
        except (ValueError, OSError):
            self.window.notice(_('Could not save phone settings. Check the layout and file permissions.'), True)
            return
        self.saved, self.revision, self.observed = data, revision, revision
        self.dirty = False
        self.window.update_controls()
        self.window.notice(_('Phone layout saved.'))

    def pair_phone(self, *_args):
        if not self.pair.is_sensitive():
            return
        config = self.window.info.get('config') or {}
        device = self.path.with_name('phone-device.json')
        try:
            previous = read_private(device)
            details = json.loads(previous) if previous is not None else {}
            if not isinstance(details, dict):
                raise ValueError
        except (ValueError, OSError, RecursionError):
            self.window.notice(_('Cannot read the saved phone. Check the file permissions before pairing.'), True)
            return
        dialog = PairPhoneDialog(self.window, fingerprint(config.get('identity')), details)
        result = dialog.run()
        method, address, pin = dialog.values()
        dialog.destroy()
        if result != Gtk.ResponseType.ACCEPT:
            return
        self.window.work(_('Pairing the phone…'), lambda: self.window.model.pair_phone(method, address, pin),
                         lambda _unused: self.window.notice(_('Phone saved. Check the connection on the phone and enable sharing.')),
                         lambda _unused: self.window.notice(_('Could not pair. Check the phone connection and authorization, then try again.'), True))


class PairPhoneDialog(Gtk.Dialog):
    """LAN uses pinned identities. USB and ADB never reuse the network address or pin."""
    def __init__(self, window, identity, previous):
        super().__init__(title=_('Pair phone'), transient_for=window, modal=True)
        self.get_style_context().add_class('niri-bridge')
        self.add_button(_('Cancel'), Gtk.ResponseType.CANCEL)
        self.accept = self.add_button(_('Save phone'), Gtk.ResponseType.ACCEPT)
        self.accept.get_style_context().add_class('suggested-action')
        body = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=14, margin=20)
        body.set_size_request(440, -1)
        self.method = combo(_('Phone connection'))
        self.method.append('lan', _('Local network'))
        self.method.append('usb', _('USB accessory'))
        self.method.append('adb', _('USB with ADB compatibility'))
        self.method.set_active_id('lan')
        body.pack_start(self.method, False, False, 0)
        self.network = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=10)
        self.network.pack_start(Gtk.Label(label=_('Allow accessibility on the phone, then start LAN sharing in NiriBridge.'), xalign=0, wrap=True), False, False, 0)
        self.host = Gtk.Entry(placeholder_text=_('Private IPv4 address'))
        self.pin = Gtk.Entry(placeholder_text=_('First 32 or all 64 digits'))
        if isinstance(previous.get('lan'), str) and isinstance(previous.get('fingerprint'), str):
            self.host.set_text(previous['lan'])
            self.pin.set_text(previous['fingerprint'])
        for label, entry in [(_('Phone address'), self.host), (_('Phone fingerprint (SHA-256)'), self.pin)]:
            entry.get_accessible().set_name(label)
            entry.connect('changed', self.refresh)
            self.network.pack_start(Gtk.Label(label=label, xalign=0), False, False, 0)
            self.network.pack_start(entry, False, False, 0)
        self.network.pack_start(Gtk.Label(label=_('Verify this computer on the phone'), xalign=0), False, False, 0)
        self.identity = identity
        own = Gtk.Label(label=grouped(identity), xalign=0, selectable=True)
        own.get_style_context().add_class('mono')
        self.network.pack_start(own, False, False, 0)
        body.pack_start(self.network, False, False, 0)
        self.hint = Gtk.Label(xalign=0, wrap=True)
        body.pack_start(self.hint, False, False, 0)
        if previous:
            body.pack_start(Gtk.Label(label=_('Saving replaces the existing phone connection. Check the identity before continuing.'), xalign=0, wrap=True), False, False, 0)
        self.get_content_area().add(body)
        self.method.connect('changed', self.refresh)
        self.show_all()
        self.refresh()

    def values(self):
        method = self.method.get_active_id()
        return (method, self.host.get_text(), self.pin.get_text()) if method == 'lan' else (method, '', '')

    def refresh(self, *_args):
        method, address, pin = self.values()
        self.network.set_visible(method == 'lan')
        valid = True
        message = ''
        if method == 'lan':
            try:
                phone_peer(address, pin)
            except OperationError as error:
                valid = False
                if error.code == 'phone_fingerprint' and pin:
                    message = str(error)
                elif error.code != 'phone_fingerprint' and address:
                    message = _('Use the private IPv4 address shown on the phone.')
            if not self.identity:
                message, valid = _('Set up this computer before pairing.'), False
        elif method == 'adb':
            message = _('Connect only the trusted phone. Enable USB debugging and authorize this computer on the phone.')
        else:
            message = _('Connect only the trusted phone by USB. Accessory mode may interrupt USB file transfer.')
        self.hint.set_text(message)
        self.hint.set_visible(bool(message))
        self.accept.set_sensitive(valid)
