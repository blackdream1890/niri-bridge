# SPDX-License-Identifier: GPL-3.0-or-later
"""UI behavior tests use simulated state and never call the live input service."""
import copy
import fcntl
import gc
import hashlib
import weakref
import json
import os
import subprocess
from pathlib import Path
import tempfile
import threading
import time
import unittest
from unittest import mock
import gi
gi.require_version('Gtk', '3.0')
from gi.repository import Gtk, Gdk, GLib
from app import Application, Window
from canvas import LayoutDraft, OPPOSITE, dock_phone, phone_drop, phone_links
from phone import PairPhoneDialog, default_profile, read_private, save_document
from model import Model, OperationError, endpoint, lan_peer_address, split_endpoint
from i18n import _


def fixture():
    edge_a = {'id': 'default', 'output': 'eDP-1', 'boundary': {'edge': 'top', 'start': 0., 'end': 1.}}
    edge_b = {'id': 'default', 'output': 'DP-1', 'boundary': {'edge': 'bottom', 'start': .05, 'end': .55}}
    local = {'edges': [edge_a], 'revision': 'a' * 64, 'outputs': {'eDP-1': {'x': 0, 'y': 0, 'width': 1920, 'height': 1200, 'scale': 1.6}}}
    peer = {'edges': [edge_b], 'revision': 'b' * 64, 'outputs': {
        'DP-1': {'x': 0, 'y': 0, 'width': 2648, 'height': 1489, 'scale': 1.45},
        'DP-2': {'x': -1490, 'y': -388, 'width': 1489, 'height': 2648, 'scale': 1.45}}}
    certificate = {'name': 'laptop', 'fingerprint': '0123456789abcdef' * 4, 'expires': '2027-09-08', 'pem': 'public-certificate-fixture'}
    config = {'revision': 'a' * 64, 'edges': [edge_a], 'peer_name': 'desktop',
              'identity': certificate, 'peer': dict(certificate, name='desktop', fingerprint='fedcba9876543210' * 4),
              'paired_devices': [
                  {'name': 'desktop', 'fingerprint': 'fedcba9876543210' * 4, 'expires': '2027-09-08', 'active': True},
                  {'name': 'office', 'fingerprint': '1234567890abcdef' * 4, 'expires': '2027-09-08', 'active': False}],
              'settings': {'connection': {'mode': 'connect', 'address': 'desktop.local:42420'},
                           'activity_devices': ['/dev/input/by-path/test-keyboard', '/dev/input/by-path/test-touchpad'], 'native_touchpads': True}}
    return {'version': '1.0.0-rc.1', 'config': config, 'outputs': local['outputs'],
            'network': {'addresses': [{'address': '192.168.50.10', 'interface': 'wlan-test'}], 'port': 42420},
            'service': {'ActiveState': 'active', 'SubState': 'running', 'UnitFileState': 'enabled'},
            'status': {'connection': 'connected', 'role': 'local', 'local_unlocked': True, 'peer_unlocked': True,
                       'peer_name': 'desktop', 'latency_ms': 1.6, 'local': local, 'peer': peer, 'configuring': False},
            'devices': {'uinput_writable': True, 'devices': [
                {'name': 'Built-in keyboard', 'path': '/dev/input/by-path/test-keyboard', 'classes': ['ID_INPUT_KEYBOARD'], 'readable': True, 'writable': True, 'available': True, 'selected': True},
                {'name': 'Precision touchpad', 'path': '/dev/input/by-path/test-touchpad', 'classes': ['ID_INPUT_TOUCHPAD'], 'readable': True, 'writable': True, 'available': True, 'selected': True}]}}


class FakeModel:
    def __init__(self):
        self.directory = tempfile.TemporaryDirectory(prefix="niri-bridge-ui-test-")
        self.config = Path(self.directory.name) / "config.toml"
        self.data = fixture()
        self.actions = []
    def load(self):
        return copy.deepcopy(self.data)
    def poll(self):
        return {k: copy.deepcopy(self.data[k]) for k in ('service', 'status')} | {'autostart': self.data.get('autostart', True)}
    def set_running(self, running):
        self.actions.append(('running', running))
        self.data['service']['ActiveState'] = 'active' if running else 'inactive'
        return self.poll()
    def stop_for_exit(self):
        return self.set_running(False)
    def set_autostart(self, enabled):
        self.actions.append(('autostart', enabled))
        self.data['autostart'] = enabled
        return self.poll()
    def apply_layout(self, request):
        self.actions.append(('layout', copy.deepcopy(request)))
        self.data['status']['local']['edges'] = request['local_edges']
        self.data['status']['peer']['edges'] = request['peer_edges']
        self.data['config']['edges'] = request['local_edges']
        return {'reconnecting': True}
    def release(self):
        self.actions.append(('release',))
        self.data['status']['role'] = 'local'
        return {}
    def save_settings(self, revision, settings):
        self.actions.append(('settings', revision, settings))
        self.data['config']['settings'] = settings
        return {}


def pump(until=lambda: False, timeout=4):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        while Gtk.events_pending():
            Gtk.main_iteration_do(False)
        if until():
            return
        time.sleep(.01)
    if not until():
        raise AssertionError('UI condition not reached')


class GeometryTests(unittest.TestCase):
    def test_dragging_changes_both_ends_and_preserves_existing_monitor_topology(self):
        f = fixture()
        d = LayoutDraft(f['status']['local'], f['status']['peer'])
        topology = copy.deepcopy(d.peer['outputs'])
        for x, y, edge in [(0, 2000, 'bottom'), (-4000, 0, 'left'), (4000, 0, 'right'), (0, -3000, 'top')]:
            d.finish_drag(x, y)
            self.assertEqual(d.local['edge']['boundary']['edge'], edge)
            self.assertEqual(d.peer['edge']['boundary']['edge'], OPPOSITE[edge])
            for node in (d.local, d.peer):
                b = node['edge']['boundary']
                self.assertTrue(0 <= b['start'] < b['end'] <= 1)
            self.assertEqual(d.peer['outputs'], topology)
    def test_addresses_round_trip_ipv4_dns_and_ipv6(self):
        for host in ['192.0.2.10', 'desktop.local', '2001:db8::1']:
            self.assertEqual(split_endpoint(endpoint(host, 42420)), (host, 42420))

    def test_connect_rejects_unspecified_addresses_but_listen_keeps_them(self):
        for host in ('0.0.0.0', '::', '0:0:0:0:0:0:0:0', '[::]'):
            with self.subTest(host=host):
                with self.assertRaises(OperationError) as error:
                    endpoint(host, 42420, 'connect')
                self.assertEqual(error.exception.code, 'peer_address_required')
                self.assertTrue(endpoint(host, 42420, 'listen').endswith(':42420'))
        with self.assertRaises(OperationError) as error:
            endpoint('  ', 42420, 'connect')
        self.assertEqual(error.exception.code, 'peer_address_required')

    def test_connect_preserves_loopback_dns_and_other_ip_addresses(self):
        for host in ('127.0.0.1', '::1', '192.0.2.10', '2001:db8::1', 'desktop.local'):
            with self.subTest(host=host):
                self.assertEqual(split_endpoint(endpoint(host, 42420, 'connect')), (host, 42420))

    def test_second_connection_uses_the_portrait_edge_without_overwriting_the_first(self):
        f = fixture()
        draft = LayoutDraft(f['status']['local'], f['status']['peer'])
        original = copy.deepcopy(draft.request())
        identifier = draft.add_connection()
        self.assertEqual(draft.local['edge']['boundary']['edge'], 'left')
        self.assertEqual(draft.peer['edge']['output'], 'DP-2')
        self.assertEqual(draft.peer['edge']['boundary']['edge'], 'right')
        self.assertGreater(draft.peer['edge']['boundary']['start'], .5)
        self.assertEqual(draft.local['edges'][0], original['local_edges'][0])
        self.assertEqual(draft.peer['edges'][0], original['peer_edges'][0])
        self.assertEqual(draft.local['edge']['id'], draft.peer['edge']['id'])
        self.assertIsNone(draft.validation_error())
        draft.select('default')
        draft.select(identifier)
        draft.local['edge']['boundary'] = copy.deepcopy(draft.local['edges'][0]['boundary'])
        self.assertEqual(draft.validation_error(), 'layout_overlap')
        draft.remove_connection()
        self.assertEqual(draft.request(), original)

    def test_missing_output_is_reported_without_silently_replacing_it(self):
        f = fixture()
        local = f['status']['local']
        local['outputs']['replacement'] = local['outputs'].pop('eDP-1')
        draft = LayoutDraft(local, f['status']['peer'])
        self.assertEqual(draft.local['edge']['output'], 'eDP-1')
        self.assertEqual(draft.validation_error(), 'output_unavailable')

    def test_old_backend_keeps_single_connection_edits_and_rejects_multiple(self):
        f = fixture()
        for node in (f['status']['local'], f['status']['peer']):
            node['edge'] = node.pop('edges')[0]
            node['edge'].pop('id')
        draft = LayoutDraft(f['status']['local'], f['status']['peer'])
        self.assertFalse(draft.supports_multiple)
        model = Model(config=Path('/unused-test-config'))
        model.rpc = mock.Mock(side_effect=[f['status'], {}])
        request = copy.deepcopy(draft.request())
        model.apply_layout(request)
        sent = model.rpc.call_args_list[-1].args[0]['layout']
        self.assertIn('local_edge', sent)
        self.assertNotIn('id', sent['local_edge'])
        self.assertIn('local_edges', request)
        draft.add_connection()
        model.rpc = mock.Mock(return_value=f['status'])
        with self.assertRaises(OperationError) as result:
            model.apply_layout(draft.request())
        self.assertEqual(result.exception.code, 'backend_update_required')
        self.assertEqual(model.rpc.call_count, 1)


class PhoneTests(unittest.TestCase):
    def test_phone_can_move_to_any_local_output_with_negative_coordinates(self):
        display = fixture()['status']['peer']
        screens = [dict(o, role='local', name=k) for k, o in display['outputs'].items()]
        profile = default_profile('office', display)
        for screen in screens:
            for side in OPPOSITE:
                with self.subTest(screen=screen['name'], side=side):
                    p = dict(profile, edge=side, start=.40, end=.60)
                    x, y = dock_phone(screen, p)
                    result = phone_drop(screens, p, x + p['width'] / 2, y + p['height'] / 2)
                    self.assertEqual(result['output'], screen['name'])
                    self.assertEqual(result['edge'], side)
                    self.assertTrue(0 <= result['start'] < result['end'] <= 1)

    def test_private_profile_rejects_stale_and_symlink_targets(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / 'phone.json'
            profile = default_profile('office', fixture()['status']['local'])
            doc = dict(version=1, selected=profile['name'], enabled=True, profiles=[profile])
            data = save_document(path, None, doc)
            self.assertEqual(read_private(path), data)
            self.assertEqual(path.stat().st_mode & 0o777, 0o600)
            with self.assertRaises(FileExistsError):
                save_document(path, None, doc)
            link = Path(folder) / 'link'
            link.symlink_to(path)
            with self.assertRaises(OSError):
                save_document(link, data, doc)
            path.chmod(0o644)
            with self.assertRaises(ValueError):
                read_private(path)

    def test_phone_presence_expires_and_ignores_invalid_status(self):
        with tempfile.TemporaryDirectory() as folder:
            model = Model(config=Path(folder) / 'config.toml')
            model.control_path = str(Path(folder) / 'control.sock')
            path = Path(folder) / 'phone.json'
            path.write_text('{"status":"active"}')
            self.assertEqual(model.phone_status()['status'], 'active')
            os.utime(path, (0, 0))
            self.assertEqual(model.phone_status(), {})
            path.write_text('unfinished')
            self.assertEqual(model.phone_status(), {})

    def test_adb_is_opt_in(self):
        model = Model(config=Path('/synthetic/config.toml'), binary='/synthetic/niri-bridge')
        model.command = mock.Mock()
        for method in ('usb', 'adb'):
            model.pair_phone(method)
            self.assertEqual(model.command.call_args.args[0],
                             [model.binary, 'phone-pair', '--config', str(model.config)] + (['--adb'] if method == 'adb' else []))

    def test_lan_pair_validates_host_and_fingerprint_before_writing(self):
        model = Model(config=Path('/synthetic/config.toml'), binary='/synthetic/niri-bridge')
        model.command = mock.Mock()
        for host, pin in [('127.0.0.1', 'a' * 32), ('0.0.0.0', 'a' * 64), ('203.0.113.1', 'b' * 32),
                          ('192.168.50.12', '0' * 31), ('192.168.50.12', 'z' * 64)]:
            with self.assertRaises(OperationError):
                model.pair_phone('lan', host, pin)
        model.command.assert_not_called()
        model.pair_phone('lan', '192.168.50.12', 'AB:cd ' * 8)
        self.assertEqual(model.command.call_args.args[0],
                         [model.binary, 'phone-pair', '--config', str(model.config), '--lan', '192.168.50.12',
                          '--fingerprint', 'abcd' * 8])


class PhoneWidgetTests(unittest.TestCase):
    def setUp(self):
        if not Gtk.init_check()[0]:
            self.skipTest('A GTK display is required')
        self.model = FakeModel()
        with mock.patch('app.Window.setup_tray'):
            self.window = Window(None, self.model)
        pump(lambda: self.window.info is not None and not self.window.busy)
        self.window.navigate('phone')
        self.page = self.window.phone

    def tearDown(self):
        self.window.destroy()
        self.model.directory.cleanup()

    def test_live_phone_profile_reaches_all_three_canvases_without_losing_drafts(self):
        page = self.page
        profile = default_profile('desk', page.local)
        doc = dict(version=1, enabled=False, selected='desk', profiles=[profile])
        old = save_document(page.path, None, doc)
        page.load()
        self.assertIsNone(self.window.editor.phone)
        doc['enabled'] = True
        updated = save_document(page.path, old, doc)
        self.window.update_status(self.model.poll())
        for area in (self.window.editor, self.window.overview_canvas, page.canvas):
            self.assertEqual(area.phone, profile)
        page.spins['width'].set_value(415)
        profile['width'] = 520
        save_document(page.path, updated, doc)
        self.window.update_status(self.model.poll())
        self.assertEqual(page.current['width'], 415)
        self.assertEqual(self.window.editor.phone['width'], 520)
        self.assertEqual(page.revision, updated)
        self.assertTrue(page.dirty)

    def test_both_phone_paths_on_all_pages_and_expiration(self):
        page = self.page
        page.enabled.set_active(True)
        page.side.set_active_id('right')
        page.save.emit('clicked')
        poll = self.model.poll()
        peer = dict(output='DP-1', boundary=dict(edge='bottom', start=.7, end=.85))
        poll['phone_status'] = dict(status='ready', peer_entry=peer)
        self.window.update_status(poll)
        for area in (self.window.editor, self.window.overview_canvas, page.canvas):
            rects = area.draft.rectangles()
            links = list(phone_links(rects, area.phone, area.peer_entry))
            self.assertEqual([(r['name'], OPPOSITE[b['edge']]) for r, b in links],
                             [('eDP-1', 'left'), ('DP-1', 'top')])
            self.assertEqual(links[1][1]['start'], .7)
        self.window.update_status(self.model.poll())
        self.assertIsNone(self.window.editor.peer_entry)

    def test_pair_dialog_defaults_to_lan_and_allows_ip_changes_without_replacing_pin(self):
        previous = {'lan': '192.168.50.12', 'fingerprint': 'b' * 32}
        dialog = PairPhoneDialog(self.window, 'a' * 64, previous)
        try:
            self.assertEqual(dialog.values(), ('lan', previous['lan'], previous['fingerprint']))
            self.assertTrue(dialog.accept.get_sensitive())
            dialog.host.set_text('0.0.0.0')
            self.assertFalse(dialog.accept.get_sensitive())
            dialog.host.set_text('10.1.2.3')
            self.assertTrue(dialog.accept.get_sensitive())
            self.assertEqual(dialog.values()[2], previous['fingerprint'])
            dialog.pin.set_text('')
            self.assertFalse(dialog.accept.get_sensitive())
            dialog.method.set_active_id('usb')
            self.assertTrue(dialog.accept.get_sensitive())
            self.assertFalse(dialog.network.get_visible())
            self.assertEqual(dialog.values(), ('usb', '', ''))
            dialog.method.set_active_id('adb')
            self.assertEqual(dialog.values(), ('adb', '', ''))
        finally:
            dialog.destroy()

    def test_usb_saves_local_layout_without_touching_pc_settings(self):
        p = self.page
        self.assertFalse(p.path.exists())
        self.assertFalse(p.enabled.get_active())
        self.assertFalse(p.allow.get_active())
        p.enabled.set_active(True)
        p.side.set_active_id('top')
        self.assertFalse(p.save.get_sensitive())
        self.assertTrue(p.hint.get_text())
        p.side.set_active_id('right')
        p.spins['start'].set_value(20)
        p.spins['end'].set_value(65)
        p.spins['width'].set_value(432)
        p.native.set_active(True)
        p.save.emit('clicked')
        data = json.loads(p.path.read_text())
        self.assertEqual(data['profiles'][0]['start'], .2)
        self.assertEqual(data['profiles'][0]['width'], 432)
        self.assertTrue(data['profiles'][0]['native_buttons'])
        self.assertEqual(data['profiles'][0]['peer_fingerprint'], '')
        self.assertFalse(p.dirty)
        self.assertEqual(self.model.actions, [])
        self.assertFalse(self.model.config.exists())
        status = self.model.poll()
        status['status'] = None
        self.window.update_status(status)
        self.assertEqual(p.current['output'], 'eDP-1')
        self.assertEqual(self.window.overview_canvas.phone, p.active)
        self.assertEqual(self.window.editor.phone, p.active)

    def test_profile_create_drag_save_switch_and_remove(self):
        from types import SimpleNamespace
        p = self.page
        original = p.current['name']
        def create(dialog):
            dialog.get_content_area().get_children()[0].set_text('Travel')
            return Gtk.ResponseType.ACCEPT
        with mock.patch.object(Gtk.Dialog, 'run', create):
            p.add.emit('clicked')
        self.assertEqual(p.current['name'], 'Travel')
        p.enabled.set_active(True)
        area = p.canvas
        pump(lambda: area.phone_hit is not None)
        x, y, w, h, displays = area.phone_hit
        output = next(r for r in displays if r['role'] == 'local')
        scale, left, top = area.transform
        self.assertTrue(area.press(area, SimpleNamespace(button=1, x=x+w/2, y=y+h/2)))
        target = SimpleNamespace(x=left + (output['x'] - 300) * scale, y=top + (output['y'] + 600) * scale)
        self.assertTrue(area.motion(area, target))
        self.assertTrue(area.release(area, target))
        self.assertEqual(p.current['edge'], 'left')
        p.save.emit('clicked')
        p.profiles.set_active_id(original)
        self.assertFalse(p.allow.get_active())
        self.assertNotEqual(p.current['edge'], 'left')
        with mock.patch.object(self.window, 'confirm', return_value=True):
            p.remove.emit('clicked')
        self.assertEqual(p.current['name'], 'Travel')
        p.save.emit('clicked')
        self.assertEqual([e['name'] for e in json.loads(p.path.read_text())['profiles']], ['Travel'])
        self.assertFalse(p.remove.get_sensitive())

    def test_phone_recovery_hints_and_changing_pc_edge_conflict(self):
        p = self.page
        p.enabled.set_active(True)
        p.save.emit('clicked')
        poll = self.model.poll()
        for state in ['pairing', 'accessibility', 'unpaired', 'hid_unavailable']:
            poll['phone_status'] = {'status': state}
            self.window.update_status(poll)
            self.assertTrue(p.hint.get_text())
            if state == 'pairing':
                self.assertIn('01234567 89abcdef', p.hint.get_text())
        self.window.edge_combo.set_active_id('bottom')
        self.assertFalse(self.window.layout_save.get_sensitive())
        self.window.edge_combo.set_active_id('left')
        self.assertTrue(self.window.layout_save.get_sensitive())

    def test_phone_control_and_relay_always_offer_release_but_manual_instances_do_not(self):
        for role, title, state in [('relaying_phone', _('Relaying phone input'), 'connected'),
                                   ('phone', _('Controlling the phone'), 'waiting')]:
            with self.subTest(role=role):
                poll = self.model.poll()
                poll['status'].update(connection=state, role=role)
                self.window.update_status(poll)
                self.assertEqual(self.window.hero_title.get_text(), title)
                self.assertTrue(self.window.release_button.get_sensitive())
                poll['unmanaged'] = True
                self.window.update_status(poll)
                self.assertFalse(self.window.release_button.get_sensitive())
        poll = self.model.poll()
        poll['status'].update(connection='waiting', role='local')
        poll['phone_status'] = {'status': 'ready'}
        self.window.update_status(poll)
        self.assertEqual(self.window.hero_title.get_text(), _('Phone ready'))
        self.assertFalse(self.window.release_button.get_sensitive())

    def test_lan_pair_button_transmits_only_after_accepting(self):
        self.model.pair_phone = mock.Mock()
        def edit(dialog):
            dialog.host.set_text('192.168.50.12')
            dialog.pin.set_text('ab12' * 8)
            return Gtk.ResponseType.ACCEPT
        with mock.patch.object(PairPhoneDialog, 'run', return_value=Gtk.ResponseType.CANCEL):
            self.page.pair.emit('clicked')
        self.model.pair_phone.assert_not_called()
        with mock.patch.object(PairPhoneDialog, 'run', edit):
            self.page.pair.emit('clicked')
        pump(lambda: not self.window.busy)
        self.model.pair_phone.assert_called_once_with('lan', '192.168.50.12', 'ab12' * 8)

    def test_rotation_is_transient_and_offline_phone_does_not_keep_the_control_badge(self):
        p = self.page
        p.enabled.set_active(True)
        p.save.emit('clicked')
        saved = p.path.read_bytes()
        poll = self.model.poll()
        poll['phone_status'] = {'status': 'active', 'width': 2800, 'height': 1272}
        self.window.update_status(poll)
        self.assertEqual(self.window.metric_labels['mode'].get_text(), _('Phone'))
        self.assertEqual(p.canvas.phone['width'], p.active['height'])
        self.assertEqual(self.window.overview_canvas.phone['width'], p.active['height'])
        self.window.update_status(self.model.poll())
        self.assertEqual(self.window.metric_labels['mode'].get_text(), _('This computer'))
        self.assertEqual(p.path.read_bytes(), saved)
        self.assertFalse(p.dirty)

    def test_relay_needs_explicit_consent_bound_to_the_chosen_certificate(self):
        p = self.page
        p.enabled.set_active(True)
        p.mode.set_active_id('relay')
        self.assertFalse(p.pair.get_visible())
        self.assertFalse(p.save.get_sensitive())
        p.allow.set_active(True)
        self.assertTrue(p.save.get_sensitive())
        with mock.patch.object(self.window, 'confirm', return_value=False):
            p.save.emit('clicked')
        self.assertFalse(p.path.exists())
        with mock.patch.object(self.window, 'confirm', return_value=True):
            p.save.emit('clicked')
        self.assertEqual(p.active['peer_fingerprint'], self.model.data['config']['peer']['fingerprint'])
        self.model.data['config']['peer']['fingerprint'] = 'a' * 64
        self.window.populate(self.model.load())
        self.assertFalse(p.allow.get_active())
        p.spins['width'].set_value(448)
        self.assertFalse(p.save.get_sensitive())
        self.assertEqual(json.loads(p.path.read_text())['profiles'][0]['peer_fingerprint'], 'fedcba9876543210' * 4)

    def test_invalid_profile_is_preserved_and_does_not_block_the_desktop(self):
        p = self.page
        p.path.write_text('unfinished')
        p.path.chmod(0o600)
        self.window.populate(self.model.load())
        self.assertTrue(p.invalid)
        self.assertFalse(p.enabled.get_sensitive())
        self.assertTrue(self.window.toggle_button.get_sensitive())
        self.assertEqual(p.path.read_text(), 'unfinished')

    def test_phone_drafts_survive_a_language_rebuild_then_reject_a_concurrent_save(self):
        p = self.page
        p.enabled.set_active(True)
        p.spins['width'].set_value(415)
        state = self.window.editing_state()
        p.path.write_text('concurrent edit')
        p.path.chmod(0o600)
        with mock.patch('app.Window.setup_tray'):
            restored = Window(None, self.model, restore_state=state)
        try:
            pump(lambda: restored.info is not None and not restored.busy)
            self.assertTrue(restored.phone.dirty)
            self.assertEqual(restored.phone.current['width'], 415)
            restored.phone.save_layout()
            self.assertEqual(p.path.read_text(), 'concurrent edit')
        finally:
            restored.destroy()


class FileChooserTests(unittest.TestCase):
    def setUp(self):
        if not Gtk.init_check()[0]:
            self.skipTest('A GTK display is required')
        self.model = FakeModel()
        with mock.patch('app.Window.setup_tray'):
            self.window = Window(None, self.model)
        pump(lambda: self.window.info is not None and not self.window.busy)
        self.window.navigate('pair')
        self.references = []
        create = Gtk.FileChooserNative.new
        def track(*args):
            dialog = create(*args)
            self.references.append(weakref.ref(dialog))
            return dialog
        self.factory = mock.patch('app.Gtk.FileChooserNative.new', side_effect=track)
        self.factory.start()

    def tearDown(self):
        self.window.destroy()
        self.factory.stop()
        self.model.directory.cleanup()

    def open_chooser(self, button):
        button.emit('clicked')
        gc.collect()
        dialog = self.references[-1]()
        self.assertIsNotNone(dialog, 'The native chooser was collected before the user could respond')
        self.assertTrue(dialog.get_visible())
        return dialog

    def test_export_stays_open_and_writes_only_the_public_pairing_file(self):
        dialog = self.open_chooser(self.window.export_button)
        destination = Path(self.model.directory.name) / 'export.pem'
        dialog.set_current_folder(str(destination.parent))
        dialog.set_current_name(destination.name)
        pump(lambda: dialog.get_filename() == str(destination))
        dialog.emit('response', Gtk.ResponseType.ACCEPT)
        pump(lambda: destination.exists() and not self.window.busy)
        self.assertEqual(destination.read_text(), self.model.data['config']['identity']['pem'])
        self.assertIsNone(self.window.file_chooser)
        self.assertEqual(self.model.actions, [])

    def test_import_cancel_and_reopen_then_review_without_changing_pairing(self):
        self.model.inspect_certificate = mock.Mock(return_value=self.model.data['config']['peer'])
        with mock.patch.object(self.window, 'review_peer') as review:
            dialog = self.open_chooser(self.window.import_button)
            self.window.import_button.emit('clicked')
            self.window.export_button.emit('clicked')
            self.assertEqual(len(self.references), 1)
            dialog.emit('response', Gtk.ResponseType.CANCEL)
            self.assertIsNone(self.window.file_chooser)
            self.model.inspect_certificate.assert_not_called()
            review.assert_not_called()
            candidate = Path(self.model.directory.name) / 'peer.pem'
            candidate.write_text('synthetic public pairing file')
            dialog = self.open_chooser(self.window.import_button)
            dialog.set_filename(str(candidate))
            pump(lambda: dialog.get_filename() == str(candidate))
            dialog.emit('response', Gtk.ResponseType.ACCEPT)
            pump(lambda: review.called)
            self.model.inspect_certificate.assert_called_once_with(candidate)
            review.assert_called_once_with(candidate, self.model.data['config']['peer'])
            self.assertIsNone(self.window.file_chooser)
            self.assertEqual(self.model.actions, [])

    def test_destroying_parent_closes_pending_chooser_without_exporting(self):
        dialog = self.open_chooser(self.window.export_button)
        destination = Path(self.model.directory.name) / 'cancelled.pem'
        dialog.set_current_folder(str(destination.parent))
        dialog.set_current_name(destination.name)
        pump(lambda: dialog.get_filename() == str(destination))
        self.window.destroy()
        self.assertFalse(dialog.get_visible())
        self.assertIsNone(self.window.file_chooser)
        dialog.emit('response', Gtk.ResponseType.ACCEPT)
        self.assertFalse(destination.exists())


class ConnectionAddressWidgetTests(unittest.TestCase):
    def setUp(self):
        if not Gtk.init_check()[0]:
            self.skipTest('A GTK display is required')
        self.model = FakeModel()
        with mock.patch('app.Window.setup_tray'):
            self.window = Window(None, self.model)
        pump(lambda: self.window.info is not None and not self.window.busy)
        self.window.navigate('pair')

    def tearDown(self):
        self.window.destroy()
        self.model.directory.cleanup()

    def test_user_switch_to_connect_clears_only_the_listening_wildcard(self):
        window = self.window
        for host in ('0.0.0.0', '::', '0:0:0:0:0:0:0:0'):
            with self.subTest(host=host):
                window.connection_mode.set_active_id('listen')
                window.host_entry.set_text(host)
                self.assertEqual(window.current_settings()['connection']['mode'], 'listen')
                window.connection_mode.set_active_id('connect')
                self.assertEqual(window.host_entry.get_text(), '')
                self.assertEqual(window.notice_label.get_text(), str(OperationError('peer_address_required')))
        for host in ('desktop.local', '192.0.2.10', '::1'):
            with self.subTest(host=host):
                window.connection_mode.set_active_id('listen')
                window.host_entry.set_text(host)
                window.connection_mode.set_active_id('connect')
                self.assertEqual(window.host_entry.get_text(), host)
        self.assertEqual(self.model.actions, [])

    def test_loading_an_old_invalid_connect_address_keeps_it_visible_for_repair(self):
        window = self.window
        for address, host in (('0.0.0.0:42420', '0.0.0.0'), ('[::]:42420', '::')):
            with self.subTest(address=address):
                self.model.data['config']['settings']['connection'] = {'mode': 'connect', 'address': address}
                window.settings_dirty = False
                window.populate(self.model.load())
                self.assertEqual(window.host_entry.get_text(), host)
                self.assertEqual(window.connection_mode.get_active_id(), 'connect')
                self.assertFalse(window.settings_dirty)
                self.assertEqual(self.model.data['config']['settings']['connection']['address'], address)
        self.assertEqual(self.model.actions, [])

    def test_invalid_connect_save_never_calls_model_or_restarts_sharing(self):
        window = self.window
        self.model.save_settings = mock.Mock()
        for host in ('0.0.0.0', '::', ''):
            with self.subTest(host=host):
                window.host_entry.set_text(host)
                window.network_save.emit('clicked')
                self.assertFalse(window.busy)
                self.assertEqual(window.notice_label.get_text(), str(OperationError('peer_address_required')))
        self.model.save_settings.assert_not_called()
        self.assertEqual(self.model.actions, [])

    def test_invalid_and_valid_address_drafts_survive_language_rebuild_state(self):
        for host in ('0.0.0.0', '::', 'new-desktop.local'):
            with self.subTest(host=host):
                self.window.host_entry.set_text(host)
                state = self.window.editing_state()
                with mock.patch('app.Window.setup_tray'):
                    restored = Window(None, self.model, restore_state=state)
                try:
                    pump(lambda: restored.info is not None and not restored.busy)
                    self.assertEqual(restored.host_entry.get_text(), host)
                    self.assertEqual(restored.connection_mode.get_active_id(), 'connect')
                    self.assertTrue(restored.settings_dirty)
                finally:
                    restored.destroy()
        self.assertEqual(self.model.actions, [])

    def test_backend_invalid_peer_address_explains_the_required_action(self):
        data = self.model.poll()
        data['status']['reason'] = 'peer_address_required'
        data['status']['connection'] = 'connecting'
        data['status']['local_unlocked'] = False
        self.window.update_status(data)
        self.assertEqual(self.window.hero_title.get_text(), _("Enter the other computer's address"))
        self.assertEqual(self.window.hero_description.get_text(), str(OperationError('peer_address_required')))
        self.assertEqual(self.window.header_badge.get_text(), _('Address required'))
        self.assertEqual(self.model.actions, [])


class LanFirewallModelTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.model = Model(config=Path(self.directory.name) / 'config.toml', helper='/synthetic/input-helper')
        self.model.config.write_text('# synthetic configuration')
        self.view = fixture()['config']
        self.view['settings']['connection'] = {'mode': 'listen', 'address': '0.0.0.0:43111'}
        self.model.manage = mock.Mock(side_effect=lambda *_args: copy.deepcopy(self.view))
        self.plan = {'version': 1, 'kind': 'lan-firewall', 'peer': '192.168.50.20',
                     'local': '192.168.50.10', 'interface': 'wlan-test', 'port': 43111}
        self.raw = json.dumps(self.plan, indent=1).encode() + b'\n'
        self.digest = hashlib.sha256(self.raw).hexdigest()
        self.calls = []
        self.privileged_result = (0, {'ok': True, 'already_allowed': False})
        self.plan_error = None
        self.plan_mode = 0o600
        self.during_authorization = None
        def run(arguments, **_kwargs):
            self.calls.append(arguments)
            if arguments[0] == 'pkexec':
                self.assertEqual(arguments[:4], ['pkexec', '/usr/bin/python3', self.model.helper, 'firewall-install'])
                path = Path(arguments[arguments.index('--plan') + 1])
                self.assertEqual(path.read_bytes(), self.raw)
                self.assertEqual(path.stat().st_mode & 0o777, 0o600)
                self.assertEqual(arguments[-2:], ['--sha256', self.digest])
                if self.during_authorization:
                    self.during_authorization()
                code, reply = self.privileged_result
                return subprocess.CompletedProcess(arguments, code, json.dumps(reply), 'untrusted raw stderr')
            self.assertEqual(arguments[:3], ['/usr/bin/python3', self.model.helper, 'firewall-plan'])
            self.assertEqual(arguments[arguments.index('--config') + 1], str(self.model.config))
            self.assertEqual(arguments[arguments.index('--peer') + 1], self.plan['peer'])
            if self.plan_error:
                return subprocess.CompletedProcess(arguments, 1, json.dumps({'ok': False, 'error': self.plan_error}), 'untrusted raw stderr')
            path = Path(arguments[arguments.index('--output') + 1])
            path.write_bytes(self.raw)
            path.chmod(self.plan_mode)
            return subprocess.CompletedProcess(arguments, 0,
                json.dumps({'ok': True, 'plan': self.plan, 'sha256': self.digest}), '')
        self.runner = mock.patch('model.subprocess.run', side_effect=run).start()
        self.addCleanup(mock.patch.stopall)

    def prepare(self):
        return self.model.prepare_firewall(self.plan['peer'], self.view['revision'], self.view['peer']['fingerprint'])

    def test_desk_grant_checks_missing_member_instead_of_the_legacy_peer(self):
        from phone import save_private
        me = self.view['identity']['fingerprint']
        target = self.view['paired_devices'][1]
        key = target['fingerprint']
        self.view['settings']['connection'] = dict(mode='connect', address='10.0.0.3:42420')
        profile = dict(name='Work', hub=me, members=[me, key], address='0.0.0.0:43111')
        scope = ('Work', profile['address'], 123)
        save_private(self.model.config.with_name('desks.json'), None,
                     dict(selected='Work', profiles=[profile]))
        status = dict(local_unlocked=True, role='local', pid=123, peer_name='Work',
                      config_path=str(self.model.config), desk=dict(online=[me], displays={me: {}}))
        self.model.poll = mock.Mock(return_value=dict(service=dict(ActiveState='active', MainPID='123'),
                                                      status=status))
        args = self.plan['peer'], self.view['revision']
        with self.assertRaises(OperationError):
            self.model.prepare_firewall(*args, self.view['peer']['fingerprint'], scope)
        prepared = self.model.prepare_firewall(*args, key, scope)
        self.assertEqual(prepared['name'], target['name'])
        self.assertEqual(self.calls[-1][-2:], ['--desk', 'Work'])
        for field, value in [('local_unlocked', False), ('role', 'sending'), ('pid', 234),
                             ('desk', dict(online=[me, key])), ('peer_name', 'Home')]:
            with mock.patch.dict(status, {field: value}), self.assertRaises(OperationError):
                self.model.grant_firewall(prepared)
        self.assertFalse(any(call[0] == 'pkexec' for call in self.calls))
        self.assertTrue(self.model.grant_firewall(prepared)['ok'])

    def test_only_confirmed_plan_is_remembered_and_scoped_to_identity_and_address(self):
        prepared = self.prepare()
        self.assertFalse(prepared.get('previously_allowed'))
        self.model.grant_firewall(prepared)
        self.assertTrue(self.prepare()['previously_allowed'])
        fresh = Model(self.model.config)
        self.assertTrue(fresh._permission_history(prepared['fingerprint'], self.digest))
        for field, value in [('interface', 'lan1'), ('port', 42421), ('local', '192.168.50.12')]:
            updated = json.dumps(dict(self.plan, **{field: value}), indent=1).encode() + b'\n'
            self.assertFalse(fresh._permission_history(prepared['fingerprint'], hashlib.sha256(updated).hexdigest()))
        history = self.model.config.with_name('lan-permissions.json')
        self.assertEqual(history.stat().st_mode & 0o777, 0o600)
        for value in [self.plan['peer'], self.plan['local'], self.view['peer']['fingerprint']]:
            self.assertNotIn(value, history.read_text())
        with mock.patch.dict(self.view['peer'], fingerprint='1'*64):
            self.assertFalse(self.prepare()['previously_allowed'])
        self.plan['peer'] = '192.168.50.21'
        self.raw = json.dumps(self.plan).encode()
        self.digest = hashlib.sha256(self.raw).hexdigest()
        self.assertFalse(self.prepare()['previously_allowed'])
        self.assertEqual(sum(call[0] == 'pkexec' for call in self.calls), 1)

    def test_cancellation_and_corrupt_receipts_never_look_like_permission(self):
        path = self.model.config.with_name('lan-permissions.json')
        path.write_bytes(b'not valid json')
        path.chmod(0o600)
        self.privileged_result = (126, {})
        with self.assertRaises(OperationError):
            self.model.grant_firewall(self.prepare())
        self.assertFalse(self.prepare()['previously_allowed'])
        self.privileged_result = (0, dict(ok=True, already_allowed=True))
        self.assertTrue(self.model.grant_firewall(self.prepare())['ok'])
        self.assertTrue(self.prepare()['previously_allowed'])
        self.assertEqual(path.read_bytes(), b'not valid json')

    def test_plan_and_privilege_bind_exact_bytes_port_and_digest_without_service_changes(self):
        prepared = self.prepare()
        self.assertEqual(len(self.calls), 1)
        self.assertEqual(prepared['plan']['port'], 43111)
        self.assertEqual(prepared['bytes'], self.raw)
        self.assertEqual(prepared['sha256'], self.digest)
        result = self.model.grant_firewall(prepared)
        self.assertTrue(result['ok'])
        self.assertEqual(len(self.calls), 2)
        self.assertEqual(self.calls[-1][0], 'pkexec')

    def test_invalid_peer_addresses_never_prepare_or_authorize(self):
        for peer in ('', '8.8.8.8', '172.32.0.1', '127.0.0.1', '169.254.1.2', '::1', '192.168.1.2/24', '192.168.1.2:43111'):
            with self.subTest(peer=peer), self.assertRaises(OperationError) as error:
                self.model.prepare_firewall(peer, self.view['revision'], self.view['peer']['fingerprint'])
            self.assertEqual(error.exception.code, 'firewall_peer_invalid')
        self.assertEqual(self.calls, [])
        self.model.manage.assert_not_called()
        for peer in ('10.0.0.2', '172.16.0.2', '192.168.1.2'):
            self.assertEqual(lan_peer_address(peer), peer)

    def test_changed_revision_or_peer_before_prepare_has_no_helper_call(self):
        for revision, fingerprint in (('changed', self.view['peer']['fingerprint']), (self.view['revision'], 'changed')):
            with self.subTest(revision=revision), self.assertRaises(OperationError) as error:
                self.model.prepare_firewall(self.plan['peer'], revision, fingerprint)
            self.assertEqual(error.exception.code, 'settings_conflict')
        self.assertEqual(self.calls, [])

    def test_changed_revision_after_prepare_cannot_authorize(self):
        prepared = self.prepare()
        self.view['revision'] = 'b' * 64
        with self.assertRaises(OperationError) as error:
            self.model.grant_firewall(prepared)
        self.assertEqual(error.exception.code, 'settings_conflict')
        self.assertEqual(len(self.calls), 1)

    def test_changed_selection_during_preparation_does_not_return_a_plan(self):
        before = copy.deepcopy(self.view)
        after = copy.deepcopy(before)
        after['peer']['fingerprint'] = 'c' * 64
        self.model.manage.side_effect = [before, after]
        with self.assertRaises(OperationError) as error:
            self.prepare()
        self.assertEqual(error.exception.code, 'settings_conflict')
        self.assertFalse(any(call[0] == 'pkexec' for call in self.calls))

    def test_only_saved_listening_configuration_can_prepare(self):
        self.view['settings']['connection']['mode'] = 'connect'
        with self.assertRaises(OperationError) as error:
            self.prepare()
        self.assertEqual(error.exception.code, 'firewall_listen_required')
        self.assertEqual(self.calls, [])

    def test_pkexec_cancellation_has_a_friendly_error_and_does_not_retry(self):
        prepared = self.prepare()
        for code in (126, 127):
            self.privileged_result = (code, None)
            with self.subTest(code=code), self.assertRaises(OperationError) as error:
                self.model.grant_firewall(prepared)
            self.assertEqual(error.exception.code, 'firewall_cancelled')
            self.assertNotIn('untrusted raw stderr', str(error.exception))
        self.assertEqual(len(self.calls), 3)

    def test_nonzero_helper_errors_are_decoded_without_raw_stderr(self):
        self.plan_error = 'firewall_inactive'
        with self.assertRaises(OperationError) as error:
            self.prepare()
        self.assertEqual(error.exception.code, 'firewall_inactive')
        self.assertNotIn('untrusted raw stderr', str(error.exception))
        self.assertFalse(any(call[0] == 'pkexec' for call in self.calls))

    def test_unfrozen_or_nonprivate_plan_cannot_authorize(self):
        self.plan_mode = 0o644
        with self.assertRaises(OperationError) as error:
            self.prepare()
        self.assertEqual(error.exception.code, 'firewall_plan_invalid')
        self.plan_mode = 0o600
        prepared = self.prepare()
        prepared['plan']['port'] = 42420
        with self.assertRaises(OperationError) as error:
            self.model.grant_firewall(prepared)
        self.assertEqual(error.exception.code, 'firewall_plan_invalid')
        self.assertFalse(any(call[0] == 'pkexec' for call in self.calls))

    def test_old_helper_network_info_failure_does_not_block_loading(self):
        self.runner.side_effect = None
        self.runner.return_value = subprocess.CompletedProcess([], 2, '', 'old helper usage')
        self.model.command = mock.Mock(side_effect=[json.dumps({'devices': []}), '{}', 'niri-bridge test'])
        self.model.poll = mock.Mock(return_value={})
        loaded = self.model.load()
        self.assertEqual(loaded['config'], self.view)
        self.assertEqual(loaded['network'], {'addresses': [], 'port': None})

    def test_configuration_edit_lock_covers_authorization_and_is_released_on_every_outcome(self):
        prepared = self.prepare()
        lock_path = self.model.config.with_suffix('.edit.lock')
        def verify_locked():
            with lock_path.open('r+b') as other:
                with self.assertRaises(BlockingIOError):
                    fcntl.flock(other, fcntl.LOCK_EX | fcntl.LOCK_NB)
            inode = lock_path.stat().st_ino
            descriptors = [int(path.name) for path in Path('/proc/self/fd').iterdir() if path.name.isdigit()]
            held = []
            for descriptor in descriptors:
                try:
                    if os.fstat(descriptor).st_ino == inode:
                        held.append(descriptor)
                except OSError:
                    pass
            self.assertTrue(held)
            self.assertTrue(all(not os.get_inheritable(descriptor) for descriptor in held))
        for outcome in ('success', 'canceled', 'exception'):
            with self.subTest(outcome=outcome):
                def authorize():
                    verify_locked()
                    if outcome == 'exception':
                        raise subprocess.TimeoutExpired('synthetic pkexec', 180)
                self.during_authorization = authorize
                self.privileged_result = (126, None) if outcome == 'canceled' else (0, {'ok': True})
                if outcome == 'success':
                    self.model.grant_firewall(prepared)
                else:
                    with self.assertRaises(OperationError):
                        self.model.grant_firewall(prepared)
                with lock_path.open('r+b') as other:
                    fcntl.flock(other, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    fcntl.flock(other, fcntl.LOCK_UN)

    def test_busy_or_unsafe_configuration_lock_prevents_privileged_call(self):
        prepared = self.prepare()
        lock_path = self.model.config.with_suffix('.edit.lock')
        descriptor = os.open(lock_path, os.O_RDWR | os.O_CREAT, 0o600)
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaises(OperationError) as error:
                self.model.grant_firewall(prepared)
            self.assertEqual(error.exception.code, 'settings_busy')
        finally:
            os.close(descriptor)
        lock_path.chmod(0o644)
        with self.assertRaises(OperationError) as error:
            self.model.grant_firewall(prepared)
        self.assertEqual(error.exception.code, 'settings_permissions')
        self.assertFalse(any(call[0] == 'pkexec' for call in self.calls))


class LanFirewallWidgetTests(unittest.TestCase):
    def setUp(self):
        if not Gtk.init_check()[0]:
            self.skipTest('A GTK display is required')
        self.model = FakeModel()
        self.model.data['config']['settings']['connection'] = {'mode': 'listen', 'address': '0.0.0.0:43111'}
        self.model.data['network'] = {'addresses': [
            {'address': '192.168.50.10', 'interface': 'wlan-test'},
            {'address': '10.0.0.10', 'interface': 'eth-test'}], 'port': 43111}
        self.prepared = {'plan': {'version': 1, 'kind': 'lan-firewall', 'peer': '192.168.50.20',
            'local': '192.168.50.10', 'interface': 'wlan-test', 'port': 43111}, 'name': 'desktop'}
        self.model.prepare_firewall = mock.Mock(return_value=self.prepared)
        self.model.grant_firewall = mock.Mock(return_value={'ok': True})
        self.model.grant_devices = mock.Mock()
        with mock.patch('app.Window.setup_tray'):
            self.window = Window(None, self.model)
        pump(lambda: self.window.info is not None and not self.window.busy)
        self.window.navigate('pair')

    def tearDown(self):
        self.window.destroy()
        self.model.directory.cleanup()

    def test_listening_preparation_copies_plain_addresses_and_shows_the_saved_port(self):
        window = self.window
        self.assertTrue(window.firewall_box.get_visible())
        self.assertTrue(window.firewall_button.get_sensitive())
        self.assertIn('43111', window.local_port_label.get_text())
        clipboard = mock.Mock()
        with mock.patch('app.Gtk.Clipboard.get', return_value=clipboard):
            for row in window.local_addresses_box.get_children():
                next(child for child in row.get_children() if isinstance(child, Gtk.Button)).emit('clicked')
        self.assertEqual(clipboard.set_text.call_args_list, [mock.call('192.168.50.10', -1), mock.call('10.0.0.10', -1)])
        self.assertEqual(self.model.actions, [])

    def test_connect_role_unpaired_and_unsaved_settings_do_not_offer_authorization(self):
        window = self.window
        window.host_entry.set_text('127.0.0.1')
        self.assertFalse(window.firewall_button.get_sensitive())
        with mock.patch.object(window, 'ask_lan_peer') as ask:
            window.allow_lan_connection()
        ask.assert_not_called()
        window.connection_mode.set_active_id('connect')
        self.assertFalse(window.firewall_box.get_visible())
        self.model.data['config']['peer'] = None
        window.settings_dirty = False
        window.populate(self.model.load())
        self.assertFalse(window.firewall_button.get_sensitive())
        self.model.prepare_firewall.assert_not_called()
        self.model.grant_firewall.assert_not_called()

    def test_canceling_address_or_scope_review_never_authorizes(self):
        window = self.window
        with mock.patch.object(window, 'ask_lan_peer', return_value=None):
            window.firewall_button.emit('clicked')
        self.model.prepare_firewall.assert_not_called()
        with mock.patch.object(window, 'ask_lan_peer', return_value='192.168.50.20'), mock.patch.object(window, 'confirm', return_value=False):
            window.firewall_button.emit('clicked')
            pump(lambda: not window.busy)
        self.model.grant_firewall.assert_not_called()
        self.assertEqual(self.model.actions, [])

    def test_address_dialog_requires_one_private_ipv4_and_names_the_paired_computer(self):
        observed = []
        def descendants(widget):
            yield widget
            if isinstance(widget, Gtk.Container):
                for child in widget.get_children():
                    yield from descendants(child)
        def respond():
            dialog = next(widget for widget in Gtk.Window.list_toplevels()
                          if isinstance(widget, Gtk.Dialog) and widget.get_transient_for() == self.window)
            entry = next(widget for widget in descendants(dialog) if isinstance(widget, Gtk.Entry))
            accept = dialog.get_widget_for_response(Gtk.ResponseType.ACCEPT)
            for value in ('', '8.8.8.8', '::1', '192.168.1.20/24', '192.168.1.20:43111'):
                entry.set_text(value)
                observed.append(not accept.get_sensitive())
            entry.set_text('192.168.50.20')
            observed.append(accept.get_sensitive())
            observed.append(any('desktop' in widget.get_text() for widget in descendants(dialog) if isinstance(widget, Gtk.Label)))
            dialog.response(Gtk.ResponseType.CANCEL)
            return False
        GLib.idle_add(respond)
        self.assertIsNone(self.window.ask_lan_peer('desktop'))
        self.assertTrue(all(observed))
        self.model.prepare_firewall.assert_not_called()
        self.assertEqual(self.model.actions, [])

    def test_confirmation_contains_exact_scope_and_success_keeps_drafts_and_sharing(self):
        window = self.window
        window.layout_dirty = True
        draft = window.editor.draft
        generation = window.poll_generation
        before = copy.deepcopy(self.model.data)
        with mock.patch.object(window, 'ask_lan_peer', return_value='192.168.50.20'), mock.patch.object(window, 'confirm', return_value=True) as confirm:
            window.firewall_button.emit('clicked')
            pump(lambda: not window.busy)
        self.model.prepare_firewall.assert_called_once_with('192.168.50.20', before['config']['revision'], before['config']['peer']['fingerprint'])
        scope = confirm.call_args.args[1]
        for value in ('192.168.50.20', '192.168.50.10', '43111', 'wlan-test'):
            self.assertIn(value, scope)
        self.model.grant_firewall.assert_called_once_with(self.prepared)
        self.model.grant_devices.assert_not_called()
        self.assertEqual(self.model.data, before)
        self.assertEqual(self.model.actions, [])
        self.assertTrue(window.layout_dirty)
        self.assertIs(window.editor.draft, draft)
        self.assertEqual(window.poll_generation, generation)
        self.assertEqual(window.notice_label.get_text(), _('LAN access is allowed.'))

    def test_previous_permission_does_not_request_admin_without_explicit_recheck(self):
        win = self.window
        self.prepared['previously_allowed'] = True
        with mock.patch.object(win, 'confirm', return_value=False) as confirm:
            win.review_firewall(self.prepared)
        self.assertIn(_('Previously allowed'), confirm.call_args.args[0])
        self.assertIn('192.168.50.20', confirm.call_args.args[1])
        self.model.grant_firewall.assert_not_called()
        self.model.grant_firewall.return_value = dict(ok=True, already_allowed=True)
        with mock.patch.object(win, 'confirm', return_value=True):
            win.review_firewall(self.prepared)
            pump(lambda: not win.busy)
        self.assertIn(_('Already allowed'), win.notice_label.get_text())
        self.model.grant_firewall.assert_called_once()
        self.assertEqual(self.model.actions, [])

    def test_inactive_firewall_and_canceled_authentication_keep_state_and_drafts(self):
        window = self.window
        window.layout_dirty = True
        before = copy.deepcopy(self.model.data)
        self.model.prepare_firewall.side_effect = OperationError('firewall_inactive')
        with mock.patch.object(window, 'ask_lan_peer', return_value='192.168.50.20'):
            window.firewall_button.emit('clicked')
            pump(lambda: not window.busy)
        self.assertEqual(window.notice_label.get_text(), str(OperationError('firewall_inactive')))
        self.assertFalse(window.notice_box.get_style_context().has_class('error'))
        self.model.grant_firewall.assert_not_called()
        self.model.prepare_firewall.side_effect = None
        self.model.grant_firewall.side_effect = OperationError('firewall_cancelled')
        with mock.patch.object(window, 'ask_lan_peer', return_value='192.168.50.20'), mock.patch.object(window, 'confirm', return_value=True):
            window.firewall_button.emit('clicked')
            pump(lambda: not window.busy)
        self.assertEqual(self.model.data, before)
        self.assertTrue(window.layout_dirty)
        self.assertEqual(self.model.actions, [])

    def test_start_checks_saved_settings_and_old_invalid_address_before_any_service_action(self):
        window = self.window
        self.model.data['service']['ActiveState'] = 'inactive'
        self.model.data['status'] = None
        window.populate(self.model.load())
        window.port_spin.set_value(43112)
        window.toggle()
        self.assertEqual(self.model.actions, [])
        self.assertEqual(window.notice_label.get_text(), _('Save local settings before starting sharing.'))
        self.model.data['config']['settings']['connection'] = {'mode': 'connect', 'address': '0.0.0.0:43111'}
        window.settings_dirty = False
        window.populate(self.model.load())
        window.toggle()
        self.assertEqual(self.model.actions, [])
        self.assertEqual(window.notice_label.get_text(), str(OperationError('peer_address_required')))

    def test_waiting_status_explains_each_role_and_links_to_preparation(self):
        window = self.window
        state = self.model.poll()
        state['status']['connection'] = 'connecting'
        for mode in ('listen', 'connect'):
            self.model.data['config']['settings']['connection']['mode'] = mode
            window.info['config']['settings']['connection']['mode'] = mode
            window.update_status(state)
            self.assertIn('desktop', window.hero_description.get_text())
            self.assertTrue(window.connection_button.get_visible())
            window.navigate('overview')
            window.connection_button.emit('clicked')
            self.assertEqual(window.stack.get_visible_child_name(), 'pair')
        self.assertEqual(self.model.actions, [])

    def test_connection_action_reveals_addresses_and_authorization_in_a_normal_window(self):
        window = self.window
        window.resize(1128, 864)
        window.navigate('overview')
        window.layout_dirty = True
        draft = window.editor.draft
        state = self.model.poll()
        state['status']['connection'] = 'connecting'
        window.update_status(state)
        page = window.stack.get_child_by_name('pair')
        page.get_vadjustment().set_value(0)
        window.connection_button.emit('clicked')
        pump(lambda: page.get_vadjustment().get_value() > 0)
        viewport = page.get_child()
        for widget in (window.host_entry, window.local_addresses_box, window.firewall_button):
            translated = widget.translate_coordinates(viewport, 0, 0)
            self.assertIsNotNone(translated)
            self.assertGreaterEqual(translated[1], 0)
            self.assertLess(translated[1], viewport.get_allocated_height())
        self.assertTrue(window.layout_dirty)
        self.assertIs(window.editor.draft, draft)
        self.assertEqual(self.model.actions, [])

    def test_start_still_requires_pairing_and_input_permissions(self):
        window = self.window
        self.model.data['service']['ActiveState'] = 'inactive'
        self.model.data['status'] = None
        peer = self.model.data['config'].pop('peer')
        window.populate(self.model.load())
        window.toggle()
        self.assertEqual(window.stack.get_visible_child_name(), 'pair')
        self.assertEqual(self.model.actions, [])
        self.model.data['config']['peer'] = peer
        self.model.data['devices']['uinput_writable'] = False
        window.populate(self.model.load())
        window.toggle()
        self.assertEqual(window.stack.get_visible_child_name(), 'preferences')
        self.assertEqual(self.model.actions, [])

    def test_start_does_not_discard_or_block_an_unsaved_layout_draft(self):
        window = self.window
        draft = window.editor.draft
        self.model.data['service']['ActiveState'] = 'inactive'
        self.model.data['status'] = None
        window.populate(self.model.load())
        window.editor.draft = draft
        window.layout_dirty = True
        window.toggle()
        pump(lambda: not window.busy)
        self.assertEqual(self.model.actions, [('running', True)])
        self.assertTrue(window.layout_dirty)
        self.assertIs(window.editor.draft, draft)


class SavedDeviceModelTests(unittest.TestCase):
    def setUp(self):
        self.model = Model(config=Path('/synthetic/config.toml'), binary='/synthetic/niri-bridge')
        self.model.ensure_managed = mock.Mock()
        self.model.controls_current_config = mock.Mock(return_value=True)
        self.model.set_running = mock.Mock()
        self.model.manage = mock.Mock(return_value={'revision': 'b' * 64})

    def test_switch_stops_before_writing_and_does_not_restart(self):
        actions = []
        self.model.set_running.side_effect = lambda running: actions.append(('running', running))
        self.model.manage.side_effect = lambda *args: actions.append(('manage', *args)) or {}
        self.model.select_peer('a' * 64, 'c' * 64)
        self.assertEqual(actions, [
            ('running', False),
            ('manage', 'select-peer', '--config', self.model.config,
             '--revision', 'a' * 64, '--fingerprint', 'c' * 64)])

    def test_failed_stop_preserves_pairing_without_management_write(self):
        self.model.set_running.side_effect = OperationError('stop_failed')
        with self.assertRaises(OperationError):
            self.model.select_peer('a' * 64, 'c' * 64)
        self.model.manage.assert_not_called()
        self.model.set_running.assert_called_once_with(False)

    def test_failed_switch_leaves_sharing_stopped(self):
        self.model.manage.side_effect = OperationError('settings_conflict')
        with self.assertRaises(OperationError) as error:
            self.model.select_peer('a' * 64, 'c' * 64)
        self.assertEqual(error.exception.code, 'settings_conflict')
        self.model.set_running.assert_called_once_with(False)

    def test_manual_instance_and_different_config_block_all_pairing_writes(self):
        for code in ('manual_instance', 'config_changed'):
            for operation in (
                    lambda: self.model.select_peer('a' * 64, 'c' * 64),
                    lambda: self.model.import_peer(Path('/synthetic/peer.pem'), 'a' * 64, 'c' * 64),
                    lambda: self.model.save_settings('a' * 64, {})):
                with self.subTest(code=code):
                    self.model.ensure_managed.side_effect = OperationError(code) if code == 'manual_instance' else None
                    self.model.controls_current_config.return_value = code != 'config_changed'
                    with self.assertRaises(OperationError) as error:
                        operation()
                    self.assertEqual(error.exception.code, code)
        self.model.set_running.assert_not_called()
        self.model.manage.assert_not_called()


class SavedDeviceWidgetTests(unittest.TestCase):
    def setUp(self):
        if not Gtk.init_check()[0]:
            self.skipTest('A GTK display is required')
        self.model = FakeModel()
        self.model.data['config']['paired_devices'][1]['name'] = 'desktop'
        self.model.select_peer = mock.Mock(return_value={})
        with mock.patch('app.Window.setup_tray'):
            self.window = Window(None, self.model)
        pump(lambda: self.window.info is not None and not self.window.busy)
        self.window.navigate('pair')
        self.other = self.model.data['config']['paired_devices'][1]['fingerprint']

    def tearDown(self):
        self.window.destroy()
        self.model.directory.cleanup()

    def test_browsing_same_name_devices_is_distinct_and_has_no_backend_effect(self):
        window = self.window
        active = window.peer_combo.get_active_id()
        self.assertFalse(window.peer_switch.get_sensitive())
        window.peer_combo.set_active_id(self.other)
        self.assertTrue(window.peer_switch.get_sensitive())
        labels = [row[0] for row in window.peer_combo.get_model()]
        self.assertEqual(len(set(labels)), 2)
        self.assertTrue(all('desktop' in label for label in labels))
        self.assertIn(self.other[:12], window.peer_combo.get_active_text())
        self.assertIn(self.other, window.peer_combo.get_tooltip_text())
        self.model.select_peer.assert_not_called()
        self.assertEqual(self.model.actions, [])
        window.peer_combo.set_active_id(active)
        window.switch_peer()
        self.model.select_peer.assert_not_called()

    def test_cancelled_switch_preserves_unsaved_settings_and_layout(self):
        window = self.window
        window.host_entry.set_text('unsaved.local')
        window.layout_dirty = True
        draft = window.editor.draft
        window.peer_combo.set_active_id(self.other)
        with mock.patch.object(window, 'confirm', return_value=False) as confirm:
            window.peer_switch.emit('clicked')
        confirm.assert_called_once()
        self.model.select_peer.assert_not_called()
        self.assertTrue(window.settings_dirty)
        self.assertTrue(window.layout_dirty)
        self.assertIs(window.editor.draft, draft)
        self.assertEqual(window.host_entry.get_text(), 'unsaved.local')
        self.assertEqual(self.model.actions, [])

    def test_successful_switch_discards_confirmed_drafts_and_loads_the_new_target(self):
        window = self.window
        window.host_entry.set_text('unsaved.local')
        window.layout_dirty = True
        window.peer_combo.set_active_id(self.other)
        def switched(_revision, fingerprint):
            config = self.model.data['config']
            for device in config['paired_devices']:
                device['active'] = device['fingerprint'] == fingerprint
            config['peer']['fingerprint'] = fingerprint
            config['settings']['connection']['address'] = 'office.local:42421'
            self.model.data['service']['ActiveState'] = 'inactive'
            self.model.data['status'] = None
        self.model.select_peer.side_effect = switched
        with mock.patch.object(window, 'confirm', return_value=True):
            window.peer_switch.emit('clicked')
            pump(lambda: not window.busy)
        self.model.select_peer.assert_called_once_with('a' * 64, self.other)
        self.assertFalse(window.settings_dirty)
        self.assertFalse(window.layout_dirty)
        self.assertIsNone(window.editor.draft)
        self.assertEqual(window.host_entry.get_text(), 'office.local')
        self.assertEqual(window.port_spin.get_value_as_int(), 42421)
        self.assertFalse(window.peer_switch.get_sensitive())
        self.assertEqual(window.toggle_button.get_label(), _('Start sharing'))

    def test_failed_switch_keeps_drafts_and_original_target(self):
        window = self.window
        original = window.info['config']['peer']['fingerprint']
        window.host_entry.set_text('unsaved.local')
        window.layout_dirty = True
        draft = window.editor.draft
        window.peer_combo.set_active_id(self.other)
        self.model.select_peer.side_effect = OperationError('settings_conflict')
        with mock.patch.object(window, 'confirm', return_value=True):
            window.peer_switch.emit('clicked')
            pump(lambda: not window.busy)
        self.assertEqual(window.info['config']['peer']['fingerprint'], original)
        self.assertTrue(window.settings_dirty)
        self.assertTrue(window.layout_dirty)
        self.assertIs(window.editor.draft, draft)
        self.assertEqual(window.host_entry.get_text(), 'unsaved.local')
        self.assertEqual(self.model.actions, [])

    def test_browsed_device_and_drafts_survive_language_rebuild_state(self):
        window = self.window
        window.peer_combo.set_active_id(self.other)
        window.host_entry.set_text('unsaved.local')
        state = window.editing_state()
        with mock.patch('app.Window.setup_tray'):
            restored = Window(None, self.model, restore_state=state)
        try:
            pump(lambda: restored.info is not None and not restored.busy)
            self.assertEqual(restored.peer_combo.get_active_id(), self.other)
            self.assertEqual(restored.host_entry.get_text(), 'unsaved.local')
            self.assertTrue(restored.settings_dirty)
            self.model.select_peer.assert_not_called()
        finally:
            restored.destroy()

    def test_old_in_flight_poll_cannot_restore_the_previous_computers_layout(self):
        window = self.window
        old_status = self.model.poll()
        normal_poll = self.model.poll
        started, release = threading.Event(), threading.Event()
        def delayed_poll():
            if not started.is_set():
                started.set()
                release.wait(3)
                return old_status
            return normal_poll()
        def switched(_revision, fingerprint):
            config = self.model.data['config']
            for device in config['paired_devices']:
                device['active'] = device['fingerprint'] == fingerprint
            config['peer']['fingerprint'] = fingerprint
            self.model.data['service']['ActiveState'] = 'inactive'
            self.model.data['status'] = None
        self.model.select_peer.side_effect = switched
        with mock.patch.object(self.model, 'poll', side_effect=delayed_poll):
            try:
                window.poll()
                pump(started.is_set)
                window.peer_combo.set_active_id(self.other)
                window.peer_switch.emit('clicked')
                pump(lambda: not window.busy)
            finally:
                release.set()
            pump(lambda: not window.poll_pending)
        self.assertEqual(window.info['config']['peer']['fingerprint'], self.other)
        self.assertIsNone(window.poll_data['status'])
        self.assertIsNone(window.editor.draft)
        self.assertEqual(window.toggle_button.get_label(), _('Start sharing'))
        self.assertEqual(self.model.actions, [])


class WidgetTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not Gtk.init_check()[0]:
            raise unittest.SkipTest('A GTK display is required')
        cls.model = FakeModel()
        cls.app = Application(cls.model, language=os.environ.get("NIRI_BRIDGE_UI_TEST_LANGUAGE", "en"))
        cls.app.set_application_id('org.niribridge.NiriBridge.Tests')
        cls.app.register(None)
        cls.tray_patch = mock.patch('app.Window.setup_tray')
        cls.tray_patch.start()
        cls.app.activate()
        cls.win = cls.app.window
        cls.win.get_titlebar().set_title('NiriBridge · UI test')
        pump(lambda: cls.win.info is not None and not cls.win.busy)
    @classmethod
    def tearDownClass(cls):
        cls.app.window.destroy()
        cls.app.quit()
        cls.model.directory.cleanup()
        cls.tray_patch.stop()
    def test_01_initial_load_does_not_modify_settings_or_startup(self):
        self.assertFalse(self.win.settings_dirty)
        self.assertFalse(self.win.layout_dirty)
        self.assertEqual(self.model.actions, [])
        self.assertEqual(self.win.hero_title.get_text(), _('Your computers are connected'))
    def test_02_pause_and_resume_use_the_real_button_handlers(self):
        self.win.toggle_button.emit('clicked')
        pump(lambda: not self.win.busy)
        self.assertEqual(self.model.actions[-1], ('running', False))
        self.assertEqual(self.win.toggle_button.get_label(), _('Start sharing'))
        self.win.toggle_button.emit('clicked')
        pump(lambda: not self.win.busy)
        self.assertEqual(self.model.actions[-1], ('running', True))
    def test_03_screen_edit_submits_both_revisions_and_edges(self):
        self.win.navigate('layout')
        self.win.edge_combo.set_active_id('bottom')
        self.win.boundary_combos['peer'].set_active_id('top')
        self.assertTrue(self.win.layout_dirty)
        self.win.layout_save.emit('clicked')
        pump(lambda: not self.win.busy)
        calls = [action for action in self.model.actions if action[0] == 'layout']
        request = calls[-1][1]
        self.assertEqual(request['local_edges'][0]['boundary']['edge'], 'bottom')
        self.assertEqual(request['peer_edges'][0]['boundary']['edge'], 'top')
        self.assertEqual(request['local_revision'], 'a' * 64)
        self.assertEqual(request['peer_revision'], 'b' * 64)
    def test_04_layout_and_status_render_at_laptop_size(self):
        self.win.resize(1000, 800)
        self.win.render_dir = Path(tempfile.mkdtemp(prefix='niri-bridge-ui-qa-'))
        self.win.render_pages()
        pump(lambda: (self.win.render_dir / 'preferences.png').exists(), timeout=5)
        for name in ['overview', 'layout', 'phone', 'pair', 'preferences']:
            self.assertGreater((self.win.render_dir / f'{name}.png').stat().st_size, 5000)
        self.assertEqual(len({(self.win.render_dir / f'{name}.png').read_bytes()
                              for name in ['overview', 'layout', 'phone', 'pair', 'preferences']}), 5)
        print('UI_QA_DIRECTORY=' + str(self.win.render_dir))


    def test_05_language_change_preserves_unsaved_settings_without_backend_changes(self):
        self.win.host_entry.set_text('edited-desktop.local')
        self.assertTrue(self.win.settings_dirty)
        before = list(self.model.actions)
        self.app.change_language('zh_CN')
        pump(lambda: self.app.window.info is not None and not self.app.window.busy)
        new = self.app.window
        self.assertEqual(new.host_entry.get_text(), 'edited-desktop.local')
        self.assertTrue(new.settings_dirty)
        self.assertEqual(new.nav['overview'].get_label(), '总览')
        self.assertEqual(self.model.actions, before)
        self.app.change_language('en')
        pump(lambda: self.app.window.info is not None and not self.app.window.busy)
        self.assertEqual(self.app.window.nav['overview'].get_label(), 'Overview')
        self.assertEqual(self.app.window.host_entry.get_text(), 'edited-desktop.local')
        self.assertEqual(self.model.actions, before)

    def test_06_pairing_requires_checked_fingerprint_and_binds_import_to_it(self):
        window = self.app.window
        certificate = self.model.data['config']['peer']
        self.model.import_peer = mock.Mock(return_value={})
        observed = []
        def review(checked, response):
            def respond():
                dialog = next(w for w in Gtk.Window.list_toplevels()
                              if isinstance(w, Gtk.Dialog) and w.get_transient_for() == window)
                accept = dialog.get_widget_for_response(Gtk.ResponseType.ACCEPT)
                observed.append(not accept.get_sensitive())
                def descendants(widget):
                    yield widget
                    if isinstance(widget, Gtk.Container):
                        for child in widget.get_children():
                            yield from descendants(child)
                checkbox = next(w for w in descendants(dialog) if isinstance(w, Gtk.CheckButton))
                checkbox.set_active(checked)
                dialog.response(response)
                return False
            GLib.idle_add(respond)
            window.review_peer(Path('/unused-public-pairing.pem'), certificate)
        review(False, Gtk.ResponseType.ACCEPT)
        review(True, Gtk.ResponseType.CANCEL)
        self.model.import_peer.assert_not_called()
        review(True, Gtk.ResponseType.ACCEPT)
        pump(lambda: not window.busy)
        self.assertTrue(all(observed))
        self.model.import_peer.assert_called_once_with(Path('/unused-public-pairing.pem'),
            self.model.data['config']['revision'], certificate['fingerprint'])


    def test_07_first_setup_preserves_selected_devices_and_name_across_language_change(self):
        before = list(self.model.actions)
        self.model.data['config'] = None
        self.model.data['status'] = None
        self.model.data['service']['ActiveState'] = 'inactive'
        self.app.change_language('en')
        pump(lambda: self.app.window.info is not None and not self.app.window.busy)
        window = self.app.window
        self.assertEqual(window.stack.get_visible_child_name(), 'setup')
        self.assertEqual(self.model.actions, before)

        window.setup_name.set_text('test-laptop')
        for index, (check, device) in enumerate(window.setup_device_checks):
            check.set_active(index == 0)
        selected = window.editing_state()['setup_devices']
        self.app.change_language('zh_CN')
        pump(lambda: self.app.window.info is not None and not self.app.window.busy)
        self.assertEqual(self.app.window.setup_name.get_text(), 'test-laptop')
        self.assertEqual(self.app.window.editing_state()['setup_devices'], selected)
        self.assertEqual(self.model.actions, before)

    def test_08_about_dialog_exposes_license_and_public_authorship(self):
        observed = {}
        def close():
            dialog = next(w for w in Gtk.Window.list_toplevels() if isinstance(w, Gtk.AboutDialog))
            observed['license'] = dialog.get_license()
            observed['copyright'] = dialog.get_copyright()
            dialog.response(Gtk.ResponseType.CLOSE)
            return False
        GLib.idle_add(close)
        self.app.window.about_dialog()
        self.assertIn('GNU GENERAL PUBLIC LICENSE', observed['license'])
        self.assertIn('blackdream1890', observed['copyright'])

    def test_09_multiple_connection_drafts_survive_selection_and_language_changes(self):
        self.model.data = fixture()
        self.app.window.settings_dirty = self.app.window.layout_dirty = False
        self.app.change_language('en')
        pump(lambda: self.app.window.info is not None and not self.app.window.busy)
        window = self.app.window
        window.navigate('layout')
        before = list(self.model.actions)
        first = copy.deepcopy(window.editor.draft.request())
        window.connection_add.emit('clicked')
        selected = window.editor.draft.selected_id
        self.assertEqual(len(window.editor.draft.connection_ids()), 2)
        window.boundary_combos['local'].set_active_id('top')
        self.assertFalse(window.layout_save.get_sensitive())
        window.boundary_combos['local'].set_active_id('left')
        window.range_spins['peer', 'start'].set_value(75)
        window.connection_combo.set_active_id('default')
        window.connection_combo.set_active_id(selected)
        self.assertEqual(window.range_spins['peer', 'start'].get_value(), 75)
        self.app.change_language('zh_CN')
        pump(lambda: self.app.window.info is not None and not self.app.window.busy)
        window = self.app.window
        self.assertEqual(window.editor.draft.selected_id, selected)
        self.assertEqual(window.range_spins['peer', 'start'].get_value(), 75)
        self.assertEqual(self.model.actions, before)
        self.assertEqual(window.editor.draft.local['edges'][0], first['local_edges'][0])
        self.assertEqual(window.editor.draft.peer['edges'][0], first['peer_edges'][0])
        self.assertTrue(window.layout_save.get_sensitive())
        window.layout_save.emit('clicked')
        pump(lambda: not window.busy)
        request = [a[1] for a in self.model.actions if a[0] == 'layout'][-1]
        self.assertEqual(len(request['local_edges']), 2)
        self.assertEqual({e['id'] for e in request['local_edges']}, {e['id'] for e in request['peer_edges']})
        window.connection_combo.set_active_id(selected)
        window.connection_remove.emit('clicked')
        self.assertEqual(window.editor.draft.request(), first)
        self.assertFalse(window.connection_remove.get_sensitive())
        self.assertTrue(window.layout_dirty)
        window.reset_layout()

    def test_10_reconnection_does_not_turn_old_peer_metadata_into_an_unsaved_draft(self):
        window = self.app.window
        window.layout_dirty = False
        complete = self.model.poll()
        identifier = complete['status']['local']['edges'][1]['id']
        window.connection_combo.set_active_id(identifier)
        before = list(self.model.actions)
        transient = copy.deepcopy(complete)
        transient['status']['peer']['edges'] = transient['status']['peer']['edges'][:1]
        transient['status']['peer_unlocked'] = None
        window.update_status(transient)
        self.assertFalse(window.layout_dirty)
        self.assertFalse(window.layout_save.get_sensitive())
        transient['status']['peer'] = None
        transient['status']['connection'] = 'connecting'
        window.update_status(transient)
        window.update_status(complete)
        self.assertFalse(window.layout_dirty)
        self.assertEqual(window.editor.draft.selected_id, identifier)
        self.assertEqual(window.editor.draft.peer['edge'], next(edge for edge in complete['status']['peer']['edges'] if edge['id'] == identifier))
        self.assertEqual(self.model.actions, before)

    def test_11_opening_an_idle_interface_does_not_start_sharing(self):
        model = FakeModel()
        model.data['service']['ActiveState'] = 'inactive'
        model.data['status'] = None
        window = Window(self.app, model)
        try:
            pump(lambda: window.info is not None and not window.busy)
            self.assertEqual(model.actions, [])
            self.assertEqual(window.toggle_button.get_label(), _('Start sharing'))
            window.toggle_button.emit('clicked')
            pump(lambda: not window.busy)
            self.assertEqual(model.actions, [('running', True)])
        finally:
            window.destroy()
            model.directory.cleanup()

    def test_12_tray_exit_stops_sharing_before_quitting_and_keeps_ui_on_failure(self):
        application = self.app
        window = application.window
        window.settings_dirty = window.layout_dirty = False
        before = len(self.model.actions)
        with mock.patch.object(application, 'quit') as quit_application:
            with mock.patch.object(self.model, 'stop_for_exit', side_effect=OperationError('stop_failed')):
                application.request_quit()
                pump(lambda: not window.busy)
            quit_application.assert_not_called()
            self.assertTrue(window.alive)
            self.assertFalse(application.quit_pending)
            self.assertEqual(len(self.model.actions), before)

            def quit_after_stop():
                self.assertEqual(self.model.actions[-1], ('running', False))
                self.assertEqual(self.model.data['service']['ActiveState'], 'inactive')

            quit_application.side_effect = quit_after_stop
            application.request_quit()
            pump(lambda: quit_application.called)
            self.assertEqual(quit_application.call_count, 1)
        application.quit_pending = application.backend_stopped = False

    def test_13_window_close_retains_the_tray_and_existing_sharing(self):
        window = self.app.window
        before = list(self.model.actions)
        with mock.patch.object(window, 'tray', object()), mock.patch.object(window, 'hide') as hide, mock.patch.object(self.app, 'request_quit') as quit_application:
            self.assertTrue(window.on_close())
            hide.assert_called_once()
            quit_application.assert_not_called()
        self.assertEqual(self.model.actions, before)




class GroupSelectionTests(unittest.TestCase):
    def setUp(self):
        import desk_choices
        from desk import group
        self.api = desk_choices
        self.blank = dict(version=1, selected='', profiles=[])
        self.pc = [letter * 64 for letter in 'abc']
        self.pcs = {key: group(key, label, {'eDP-1': dict(x=0, y=0, width=1920, height=1200)})
                    for key, label in zip(self.pc, ['Desktop', 'Studio', 'Laptop'])}
        self.pcs[self.pc[0]].append(dict(id=self.pc[0], label='Desktop', output='DP-2',
                                          x=-1080, y=-320, width=1080, height=1920))
        self.mobile = ['m-' + letter * 32 for letter in 'de']
        self.bindings = {key: dict(address=f'192.168.1.{i + 10}', pin=key[2:], native_buttons=False)
                         for i, key in enumerate(self.mobile)}
        self.shapes = {key: [dict(id=key, label=label, output='Android', x=0, y=0, width=w, height=h)]
                       for key, label, w, h in zip(self.mobile, ['Phone', 'Slate'], (354, 1080), (780, 760))}

    def propose(self, host, devices, doc=None):
        from desk import arrange, validate_map
        return self.api.propose(doc or self.blank, host, devices, self.pc, self.pcs, self.bindings,
                                self.shapes, arrange, validate_map)

    def test_every_pc_phone_tablet_group_host_member_and_switch(self):
        from itertools import combinations
        from desk import validate
        count = hosts = views = 0
        participating = []
        for n in range(1, 4):
            for pcs in combinations(self.pc, n):
                for m in range(3):
                    if n + m < 2:
                        continue
                    for mobile in combinations(self.mobile, m):
                        count += 1
                        devices = set(pcs + mobile)
                        for host in pcs:
                            hosts += 1
                            profile = self.propose(host, devices)
                            self.assertEqual(set(profile['members']), set(pcs))
                            self.assertEqual(set(profile['android']), set(mobile))
                            self.assertEqual({s['id'] for s in profile['screens']}, devices)
                            self.assertEqual(len(profile['screens']), n + m + (self.pc[0] in pcs))
                            saved = dict(self.blank, selected=profile['name'], profiles=[profile])
                            validate(saved, host)
                            self.assertEqual(self.propose(host, devices, saved), profile)
                            for local in pcs:
                                views += 1
                                result = profile if local == host else dict(profile, android={}, address='192.168.1.12:42420')
                                doc = self.api.accept_preview(self.blank, result, local, self.pc)
                                validate(doc, local)
                                self.assertEqual(doc['selected'], '')
                                self.assertEqual(doc['profiles'], [result])
                                self.assertEqual(self.api.accept_preview(doc, result, local, self.pc), doc)
                                if local != host:
                                    self.assertFalse(self.api.catalogue(doc, local)[1])
                                participating.append((local, doc))
        self.assertEqual((count, hosts, views), (25, 45, 93))
        for me in self.pc:
            self.assertEqual(sum(local == me for local, _doc in participating), 31)
        for local, prior in participating:
            for other, new in participating:
                if local != other:
                    continue
                proposed = new['profiles'][0]
                original = copy.deepcopy(prior)
                preview = self.api.accept_preview(prior, proposed, local, self.pc)
                self.assertEqual(prior, original)
                self.assertIn(proposed, preview['profiles'])
                self.assertEqual(preview['selected'], '')
        self.assertEqual(self.blank['profiles'], [])

    def test_geometry_changes_rebuild_only_the_preview_and_preserve_offline_outputs(self):
        from desk import arrange, validate_map
        host, peer, _other = self.pc
        p = self.propose(host, {host, peer})
        doc = dict(self.blank, selected=p['name'], profiles=[p])
        before = copy.deepcopy(doc)
        self.pcs[host][1].update(x=0, y=-1920)
        self.pcs[peer] += [dict(self.pcs[peer][0], x=1920, output='DP-1'),
                           dict(self.pcs[peer][0], x=3840, output='DP-2')]
        layout = self.propose(host, {host, peer}, doc)
        self.assertEqual(layout['name'], p['name'])
        for key, rows in self.api.groups(layout['screens']).items():
            self.assertEqual(self.api.geometry(rows), self.api.geometry(self.pcs[key]))
        offline = self.api.propose(doc, host, {host, peer}, self.pc, self.pcs, self.bindings,
                                   self.shapes, arrange, validate_map, detected={host})
        self.assertEqual(len(self.api.groups(offline['screens'])[peer]), 1)
        self.assertEqual(doc, before)

    def test_relative_display_positions_matter_but_translation_does_not(self):
        a, b, _c = self.pc
        p = self.propose(a, [a, b])
        doc = dict(self.blank, selected=p['name'], profiles=[p])
        for screen in self.pcs[a]:
            screen['x'] += 800
        self.assertEqual(self.propose(a, [a,b], doc), p)
        self.pcs[a][1].update(x=800, y=-1920)
        changed = self.propose(a, [a,b], doc)
        self.assertNotEqual(changed['screens'], p['screens'])
        rows = self.api.groups(changed['screens'])[a]
        self.assertEqual(rows[0]['x'], rows[1]['x'])

    def test_direct_mobile_requires_its_own_binding_and_isolates_prior_desk(self):
        host, other, _third = self.pc
        phone, tablet = self.mobile
        original = self.propose(host, [host, other, phone])
        replica = dict(original, android={}, address='192.168.1.15:42420')
        doc = dict(self.blank, selected=replica['name'], profiles=[replica])
        self.assertFalse(self.api.catalogue(doc, other)[1])
        direct = self.propose(other, [other, tablet])
        self.assertEqual(direct['members'], [other])
        self.assertEqual(list(direct['android']), [tablet])
        with self.assertRaises(ValueError):
            self.api.accept_preview(self.blank, original, other, self.pc)
        with self.assertRaises(ValueError):
            self.api.accept_preview(self.blank, replica, other, [])
        with self.assertRaises(ValueError):
            self.api.accept_preview(doc, dict(direct, name=replica['name']), other, self.pc)
        with self.assertRaises(ValueError):
            self.propose(host, [host])
        self.bindings[tablet]['address'] = self.bindings[phone]['address']
        with self.assertRaises(ValueError):
            self.propose(host, [host, phone, tablet])
        self.assertEqual(self.api.device_type(self.shapes[phone][0]), _('Phone'))
        self.assertEqual(self.api.device_type(self.shapes[tablet][0]), _('Tablet'))


class DeskHealthTests(unittest.TestCase):
    def setUp(self):
        import desk_health
        self.health = desk_health
        self.model = FakeModel()
        self.addCleanup(self.model.directory.cleanup)
        config = self.model.data['config']
        self.a, self.b = [config[k]['fingerprint'] for k in ('identity', 'peer')]
        screens = [dict(id=k, label=name, x=1920*i, y=0, width=1920, height=1200, output='eDP-1')
                   for i, (k, name) in enumerate(((self.a, 'Host'), (self.b, 'Laptop')))]
        self.profile = dict(name='Home', hub=self.a, address='0.0.0.0:42420',
                            members=[self.a, self.b], android={}, screens=screens)
        self.view = dict(screens=screens, token='current', revision=7, displays={self.a: {}},
                         phones={}, online=[self.a], shared_edit=True)
        self.model.data['service']['MainPID'] = '123'
        self.model.data['status'].update(peer_name='Home', pid=123, connection='waiting', desk=self.view)
        self.event = desk_health.Incident('Home', 123, 'in', '192.168.1.10', '192.168.1.20')
        self.wifi = ('wlan0', '00000000-1111-2222-3333-444444444444')

    def window(self):
        from phone import save_private
        self.path = self.model.config.with_name('desks.json')
        self.raw = save_private(self.path, None, dict(version=1, selected='Home', profiles=[self.profile]))
        with mock.patch('app.Window.setup_tray'):
            win = Window(None, self.model)
        self.addCleanup(win.destroy)
        pump(lambda: win.info is not None and not win.busy)
        return win

    def test_retry_cache_is_scoped_to_the_running_session_and_complete_endpoint(self):
        p = dict(self.profile, address='192.168.1.10:42420')
        data = self.model.poll()
        data['status'].update(connection='connecting', desk=None)
        event = self.health.Incident('Home', 123, 'out', self.event.remote, self.event.local)
        for profile, state in [
                (dict(p, address='192.168.1.10:42421'), {}),
                (dict(p, hub='new', members=['new', self.b]), {}),
                (dict(p, members=[self.a, self.b, 'third']), {}),
                (p, {'role': 'sending'}), (p, {'configuring': True}),
                (p, {'pid': 987}), (p, {'reason': 'authentication_failed'}),
                (p, {'local_unlocked': False}), (p, {'peer_name': 'Work'})]:
            monitor = self.health.DeskHealth()
            with mock.patch('desk_health.incident', side_effect=[event, None]):
                self.assertEqual(monitor.poll(data, p, self.b), (event, None))
                changed = dict(data, status=dict(data['status'], **state))
                self.assertEqual(monitor.poll(changed, profile, self.b), (None, None))

    def test_unauthenticated_pending_request_never_names_an_offline_peer_or_resets_live_pc(self):
        p = dict(self.profile, members=[self.a, self.b, 'missing'])
        data = self.model.poll()
        title, advice = self.health.advice(p, self.a, data['status'], self.event)
        self.assertNotIn('Laptop', title + advice)
        self.assertNotIn(self.event.remote, title + advice)
        data['status']['desk'].update(displays={self.a: {}, self.b: {}}, online=[self.a, self.b])
        self.assertIsNone(self.health.context_key(data, p, self.a))

    def test_matching_network_is_only_a_preview_and_ties_are_not_guessed(self):
        from ipaddress import IPv4Interface
        nets = {IPv4Interface('192.168.1.20/24')}
        old = dict(self.profile, address='10.2.0.2:42500')
        home = dict(self.profile, name='Home LAN', address='192.168.1.10:42420')
        other = dict(home, name='Other')
        suggest = self.health.suggestion
        self.assertEqual(suggest([old, home], old, self.b, nets), home['name'])
        self.assertIsNone(suggest([old, home, other], old, self.b, nets))
        self.assertIsNone(suggest([old, home], home, self.b, nets))
        self.assertIsNone(suggest([dict(home, address='192.168.1.20:42420')], old, self.b, nets))
        self.assertIsNone(suggest([home], old, self.b, set()))
        self.assertIsNone(suggest([home], old, self.a, nets))
        self.assertEqual(self.model.actions, [])

    def test_idle_host_can_follow_matching_desk_without_disrupting_an_active_one(self):
        net = {self.health.ipaddress.IPv4Interface('192.168.1.20/24')}
        p = self.profile
        office = dict(p, name='Office', hub=self.b, address='192.168.1.10:42420')
        monitor = self.health.DeskHealth()
        with mock.patch('desk_health.local_networks', return_value=net):
            data = self.model.poll()
            self.assertEqual(monitor.preview(data, [p, office], p, self.a), 'Office')
            for changes in [dict(online=[self.a, self.b]), dict(phones={'m': ('ready', 800, 1200)}),
                            dict(phones={'m': ('pairing', 0, 0)})]:
                state = dict(data, status=dict(data['status'], desk=dict(self.view, **changes)))
                self.assertIsNone(monitor.preview(state, [p, office], p, self.a))
            other = dict(office, name='Other')
            self.assertIsNone(monitor.preview(data, [p, office, other], p, self.a))
            extra = dict(office, screens=office['screens'] + [dict(id='m-extra')])
            self.assertIsNone(monitor.preview(data, [p, extra], p, self.a))
            self.assertIsNone(self.health.local_for_host('192.168.1.10', net | {
                self.health.ipaddress.IPv4Interface('192.168.1.21/24')}))
        self.assertEqual(self.model.actions, [])

    def test_recommended_preview_reads_fresh_host_geometry_and_shows_local_address_on_failure(self):
        win = self.window()
        target = dict(self.profile, name='Office', hub=self.b, address='192.168.1.10:42421')
        win.desks.saved['profiles'].append(target)
        win.desks.discard()
        win.update_status(dict(self.model.poll(), recommend='Office'))
        self.assertTrue(win.preview_button.get_visible())
        self.assertTrue(win.preview_button.get_style_context().has_class('suggested-action'))
        self.assertFalse(win.toggle_button.get_style_context().has_class('suggested-action'))
        self.assertFalse(win.admit_button.get_visible())
        self.model.manage = mock.Mock(side_effect=OperationError('desk_preview_failed'))
        with mock.patch('desk.local_networks', return_value={self.health.ipaddress.IPv4Interface('192.168.1.20/24')}):
            win.preview_button.clicked()
            pump(lambda: not win.busy)
        self.assertIn('192.168.1.20', win.notice_label.get_text())
        self.assertEqual(win.desks.choice, 'Home')
        fresh = dict(target, screens=[dict(s, y=450) for s in target['screens']])
        self.model.manage = mock.Mock(return_value=fresh)
        win.update_status(dict(self.model.poll(), recommend='Office'))
        win.preview_button.clicked()
        pump(lambda: not win.busy)
        self.assertEqual(self.model.manage.call_args.args[-4:], ('--address', '192.168.1.10', '--port', 42421))
        self.assertEqual(win.desks.draft, fresh)
        self.assertEqual(self.model.actions, [])
        self.assertEqual(read_private(self.path), self.raw)

    def test_host_only_offers_access_for_the_missing_member(self):
        other = self.model.data['config']['paired_devices'][1]
        self.profile['members'].append(other['fingerprint'])
        self.profile['screens'].append(dict(self.profile['screens'][0], id=other['fingerprint'], x=3840))
        self.view['displays'][self.b] = {}
        self.view['online'].append(self.b)
        win = self.window()
        self.assertEqual(win.missing_computers(), {other['fingerprint']: other['name']})
        self.assertTrue(win.admit_button.get_visible())
        with mock.patch.object(win, 'ask_lan_peer', return_value=None) as ask:
            win.admit_button.clicked()
            ask.assert_called_once_with(other['name'])
            ask.reset_mock()
            self.assertTrue(win.firewall_button.get_sensitive())
            win.firewall_button.clicked()
            ask.assert_called_once_with(other['name'])
        self.model.data['status']['local_unlocked'] = False
        win.update_status(self.model.poll())
        self.assertFalse(win.admit_button.get_visible())
        self.assertEqual(self.model.actions, [])

    def test_join_defaults_to_matching_host_not_first_pair_or_ambiguous_member(self):
        invited = self.model.data['config']['paired_devices'][1]['fingerprint']
        self.profile['members'].append(invited)
        self.profile['screens'].append(dict(self.profile['screens'][0], id=invited, x=3840))
        win = self.window()
        proposal = dict(self.profile, name='Office', hub=invited, address='192.168.1.10:42429')
        self.model.manage = mock.Mock(return_value=proposal)
        def ambiguous(dialog):
            self.assertFalse(dialog.get_widget_for_response(Gtk.ResponseType.OK).get_sensitive())
            return Gtk.ResponseType.CANCEL
        with mock.patch.object(Gtk.Dialog, 'run', ambiguous):
            win.desks.join_desk()
        self.model.manage.assert_not_called()
        win.desks.saved['profiles'].extend([proposal, dict(proposal, name='Other', address='10.0.0.1:42345')])
        win.desks.discard()
        win.update_status(dict(self.model.poll(), recommend='Office'))
        with mock.patch.object(Gtk.Dialog, 'run', return_value=Gtk.ResponseType.OK):
            win.desks.join_desk()
        pump(lambda: not win.busy)
        self.assertEqual(self.model.manage.call_args.args[-6:],
                         ('--hub', invited, '--address', '192.168.1.10', '--port', 42429))
        self.assertEqual(win.desks.choice, 'Office')
        self.assertEqual(read_private(self.path), self.raw)

    def test_editor_restores_host_port_together_with_address(self):
        from desk import host_addresses
        home = dict(self.profile, address='192.168.1.10:42420')
        changed = dict(home, address='192.168.1.11:42421')
        profiles = [home, changed]
        self.assertEqual(host_addresses(profiles, self.b, home)[self.a], ('192.168.1.10', 42420))
        self.assertEqual(host_addresses(profiles[::-1], self.b, None)[self.a], ('', 42420))
        self.assertEqual(host_addresses(profiles, self.b, changed)[self.a], ('192.168.1.11', 42421))

    def test_phone_state_is_never_shown_on_an_inactive_preview(self):
        screens = [dict(id='m-test'), dict(id='second')]
        live = dict(self.view, phones={'m-test': ('locked', 10, 12)})
        captions = self.health.captions
        self.assertEqual(captions(screens,live,True,self.a)['m-test'],_('Locked'))
        self.assertEqual(set(captions(screens,live,False,self.a).values()), {_('Paused')})

    def test_no_recommendations_on_stop_lock_manual_instance_or_wrong_service(self):
        p = dict(self.profile, address='10.0.0.2:42420')
        data = self.model.poll()
        data['status'].update(connection='connecting', desk=None)
        working = dict(p, name='Other', address='192.168.1.10:42420')
        monitor = self.health.DeskHealth()
        with mock.patch('desk_health.local_networks', return_value={self.health.ipaddress.IPv4Interface('192.168.1.20/24')}):
            self.assertEqual(monitor.preview(data, [p, working], p, self.b), 'Other')
            for update in [dict(status=None, service={'ActiveState':'inactive'}), dict(unmanaged=True),
                           dict(service={'ActiveState':'active', 'MainPID':'3'}),
                           dict(status=dict(data['status'], local_unlocked=False)),
                           dict(status=dict(data['status'], configuring=True)),
                           dict(status=dict(data['status'], peer_name='different'))]:
                self.assertIsNone(monitor.preview(dict(data, **update), [p, working], p, self.b))

    def test_wifi_change_during_session_check_does_not_restore_previous_profile(self):
        current = [self.wifi]
        def switch():
            current[0] = ('wlan0', '11111111-0000-0000-0000-000000000001')
            return {}
        with mock.patch.object(self.model, 'poll', side_effect=switch), \
                mock.patch('desk_health.incident', return_value=self.event), \
                mock.patch('desk_health.wifi_for', side_effect=lambda _event: current[0]), \
                mock.patch('desk_health.subprocess.run') as run:
            with self.assertRaises(OperationError):
                self.health.reconnect(self.model, self.profile, self.a, self.event, self.wifi)
            run.assert_not_called()

    def test_wrong_desk_explains_which_settings_to_compare(self):
        win = self.window()
        self.model.data['status'].update(connection='connecting', reason='desk_mismatch', desk=None)
        win.update_status(self.model.poll())
        self.assertEqual(win.hero_title.get_text(), _('Different desks selected'))
        self.assertFalse(win.reconnect_button.get_visible())
        self.assertTrue(win.desks.network_row.get_visible())
        self.assertEqual(win.desks.network_label.get_text(), win.hero_description.get_text())
        self.assertEqual(self.model.actions, [])

    def test_android_shortcut_drops_checked_pc_only_after_confirmed_add(self):
        win = self.window()
        def descendants(widget):
            yield widget
            if isinstance(widget, Gtk.Container):
                for child in widget.get_children():
                    yield from descendants(child)
        key = 'm-' + '1'*32
        def add(_dialog, phones, shapes):
            phones[key] = dict(address='192.168.1.30', pin='1'*32, native_buttons=False)
            shapes[key] = [dict(id=key, output='Android', label='Tablet', x=0, y=0, width=760, height=1080)]
        def run(dialog):
            check = next(c for c in descendants(dialog) if isinstance(c, Gtk.CheckButton))
            check.set_active(True)
            shortcut = next(c for c in descendants(dialog) if isinstance(c, Gtk.Button)
                            and c.get_label() == _('This computer + Android'))
            with mock.patch('desk.add_mobile'):
                shortcut.clicked()
            self.assertTrue(check.get_active())
            with mock.patch('desk.add_mobile', side_effect=add):
                shortcut.clicked()
            selected = [c.get_label() for c in descendants(dialog) if isinstance(c, Gtk.CheckButton) and c.get_active()]
            self.assertEqual(len(selected), 1)
            self.assertIn('Tablet', selected[0])
            return Gtk.ResponseType.OK
        with mock.patch.object(Gtk.Dialog, 'run', run):
            win.desks.pick_devices()
        self.assertEqual(win.desks.draft['members'], [self.a])
        self.assertEqual(list(win.desks.draft['android']), [key])
        self.assertEqual(read_private(self.path), self.raw)
        self.assertEqual(self.model.actions, [])

    def test_join_reads_a_preview_without_changing_saved_selection_or_starting(self):
        win = self.window()
        proposal = dict(self.profile, name='At work', hub=self.b, address='192.168.1.60:42420')
        self.model.manage = mock.Mock(return_value=proposal)
        with mock.patch.object(Gtk.Dialog, 'run', return_value=Gtk.ResponseType.OK):
            win.desks.join_desk()
        pump(lambda: not win.busy)
        self.assertEqual(win.desks.choice, 'At work')
        self.assertEqual(win.desks.active, 'Home')
        self.assertTrue(win.desks.dirty)
        self.assertEqual(self.model.actions, [])
        self.assertEqual(read_private(self.path), self.raw)
        win.desks.discard()
        self.assertEqual(win.desks.choice, 'Home')

    def test_stalled_handshakes_require_own_socket_and_retries(self):
        stalled = self.health.stalled_socket
        port = f'{42420:04X}'
        host = ('0.0.0.0', 42420)
        listener = f'0: 00000000:{port} 00000000:0000 0A 0:0 0:0 00000000 1000 0 25'
        incoming = f'1: 0A01A8C0:{port} 1401A8C0:C00A 03 0:0 0:0 00000002 0 0 0'
        rows = [incoming, listener]
        self.assertEqual(stalled(rows, {'25'}, host, True), (self.event.local, self.event.remote))
        self.assertIsNone(stalled(rows, {'26'}, host, True))
        self.assertIsNone(stalled(rows, {'25'}, ('0.0.0.0', 42421), True))
        self.assertIsNone(stalled([listener, incoming.replace('00000002', '00000000')], {'25'}, host, True))
        outgoing = f'2: 1401A8C0:C00A 0A01A8C0:{port} 02 0:0 0:0 00000001 1000 0 26'
        self.assertEqual(stalled([outgoing], {'26'}, (self.event.local, 42420), False),
                         (self.event.remote, self.event.local))
        self.assertIsNone(stalled([outgoing], {'25'}, (self.event.local, 42420), False))

    def test_healthy_locked_inactive_and_unmanaged_are_never_probed(self):
        data, p = self.model.poll(), self.profile
        with mock.patch('desk_health.os.readlink', side_effect=AssertionError), mock.patch('desk_health._query') as query:
            for overrides in [dict(local_unlocked=False), dict(role='sending'), dict(reason='authentication_failed'),
                              dict(desk=dict(self.view, displays={self.a: {}, self.b: {}}))]:
                state = dict(data, status=dict(data['status'], **overrides))
                self.assertIsNone(self.health.incident(state, p, self.a))
            for state in [dict(data, unmanaged=True), dict(data, service={'ActiveState': 'inactive'})]:
                self.assertIsNone(self.health.incident(state, p, self.a))
            query.assert_not_called()

    def test_only_the_direct_current_wireless_profile_can_be_reactivated(self):
        route = dict(dev='wlan0', prefsrc=self.event.local)
        response = 'wifi\n100 (connected)\n' + self.wifi[1]
        for path, info, expected in [
                (route, response, self.wifi),
                (route, response.replace('wifi', 'ethernet'), None),
                (route, response.replace('100', '30'), None),
                (dict(route, gateway='192.168.1.1'), response, None),
                (dict(route, prefsrc='192.168.1.2'), response, None),
                (route, 'wifi\n100\ninvalid', None)]:
            with mock.patch('desk_health._query', side_effect=[json.dumps([path]), info]):
                self.assertEqual(self.health.wifi_for(self.event), expected)

    def test_changed_network_or_recovered_link_cancels_repair(self):
        args = self.model, self.profile, self.a, self.event, self.wifi
        with mock.patch('desk_health.incident', return_value=self.event) as check, \
                mock.patch('desk_health.wifi_for', return_value=self.wifi) as wifi, \
                mock.patch('desk_health.subprocess.run') as run:
            self.health.reconnect(*args)
            self.assertEqual(run.call_args.args[0], ['/usr/bin/nmcli', '--wait', '15', 'connection', 'up',
                                                   'uuid', self.wifi[1], 'ifname', 'wlan0'])
            wifi.return_value = ('wlan1', self.wifi[1])
            with self.assertRaises(OperationError):
                self.health.reconnect(*args)
            wifi.return_value = self.wifi
            check.return_value = None
            with self.assertRaises(OperationError):
                self.health.reconnect(*args)
            self.assertEqual(run.call_count, 1)

    def test_client_timeout_is_not_a_firewall_diagnosis_and_recovery_waits_for_input(self):
        self.profile.update(hub=self.b, address='192.168.1.30:42420')
        win = self.window()
        status = self.model.data['status']
        status.update(connection='connecting', reason='desk_timeout', desk=None, desk_failures=42)
        win.update_status(self.model.poll())
        self.assertIn('42', win.hero_description.get_text())
        self.assertIn('Laptop', win.hero_title.get_text())
        self.assertFalse(win.admit_button.get_visible())
        self.assertNotIn(_('Allow a computer to join'), win.hero_description.get_text())
        self.assertEqual(win.desks.network_label.get_text(), win.hero_description.get_text())
        self.view.update(online=[self.a, self.b], displays={self.a: {}, self.b: {}})
        status.update(connection='connected', reason=None, desk=self.view, desk_failures=0, capture_ready=False)
        win.update_status(self.model.poll())
        self.assertNotEqual(win.header_badge.get_text(), _('Reconnected'))
        status.update(capture_ready=True)
        win.update_status(self.model.poll())
        self.assertEqual(win.header_badge.get_text(), _('Reconnected'))
        status.update(local_unlocked=False)
        win.update_status(self.model.poll())
        self.assertNotEqual(win.header_badge.get_text(), _('Reconnected'))
        self.assertEqual(self.model.actions, [])

    def test_known_member_loss_keeps_other_devices_and_never_prompts_for_permissions(self):
        win = self.window()
        self.view.update(online=[self.a, self.b], displays={self.a: {}, self.b: {}})
        self.model.data['status'].update(connection='connected', capture_ready=True)
        win.update_status(self.model.poll())
        self.view.update(online=[self.a], displays={self.a: {}})
        self.model.data['status'].update(connection='waiting', capture_ready=False)
        win.update_status(self.model.poll())
        self.assertFalse(win.admit_button.get_visible())
        self.assertTrue(win.firewall_button.get_sensitive())
        self.assertIn('Laptop', win.hero_title.get_text())
        self.assertEqual(win.header_badge.get_text(), _('Waiting for reconnection'))
        self.assertTrue(win.details_button.get_visible())
        self.assertFalse(win.toggle_button.get_style_context().has_class('suggested-action'))
        self.model.network_info = mock.Mock(return_value=self.model.data['network'])
        with mock.patch.object(Gtk.Dialog, 'run', return_value=Gtk.ResponseType.CLOSE) as modal, \
                mock.patch.object(win, 'ask_lan_peer') as ask:
            win.details_button.clicked()
            pump(lambda: not win.busy)
            modal.assert_called_once()
            ask.assert_not_called()
        self.assertEqual(self.model.actions, [])

    def test_check_host_shows_live_lan_and_desk_port_without_switching(self):
        self.profile.update(hub=self.b, address='192.168.1.30:42424')
        win = self.window()
        self.model.data['status'].update(connection='connecting', reason='desk_timeout',
                                         desk=None, desk_failures=2)
        win.update_status(self.model.poll())
        self.model.network_info = mock.Mock(return_value=self.model.data['network'])
        observed = []
        def respond(dialog):
            for line in dialog.get_content_area().get_children():
                if isinstance(line, Gtk.Box):
                    observed.extend(w.get_text() for w in line.get_children() if isinstance(w, Gtk.Label))
            return Gtk.ResponseType.APPLY
        with mock.patch.object(Gtk.Dialog, 'run', respond), mock.patch.object(win.desks, 'join_desk') as join:
            win.details_button.clicked()
            pump(lambda: not win.busy)
            join.assert_called_once_with(check_address=True)
        self.assertTrue({'42424', '192.168.1.30', '192.168.50.10'} <= set(observed))
        self.assertEqual(read_private(self.path), self.raw)
        self.assertEqual(self.model.actions, [])

    def test_retry_explanations_are_distinct_and_cleared_on_identity_or_session_change(self):
        self.profile.update(hub=self.b, address='192.168.1.30:42424')
        win = self.window()
        status = self.model.data['status']
        reasons = ['desk_timeout', 'desk_network_down', 'desk_unreachable', 'desk_refused',
                   'desk_interrupted', 'authentication_failed', 'protocol_mismatch', 'desk_mismatch',
                   'desk_input_failed']
        titles = set()
        for reason in reasons:
            status.update(connection='connecting', reason=reason, desk=None, desk_failures=3)
            win.update_status(self.model.poll())
            titles.add(win.hero_title.get_text())
            self.assertNotIn(_('Allow a computer to join'), win.hero_description.get_text())
            self.assertFalse(win.reconnect_button.get_visible())
            if reason == 'desk_refused':
                self.assertIn('42424', win.hero_description.get_text())
        self.assertEqual(len(titles), len(reasons))
        self.assertTrue(win.desk_progress.pending)
        self.model.data['service']['MainPID'] = '124'
        status.update(pid=124, desk_failures=0, reason=None)
        win.update_status(self.model.poll())
        self.assertFalse(win.desk_progress.pending)
        self.assertEqual(self.model.actions, [])

    def test_permission_is_not_connectivity_and_a_phone_can_still_be_offline(self):
        win = self.window()
        scoped = dict(fingerprint=self.b, desk=('Home', self.profile['address'], 123))
        win.desk_progress.permission_checked(dict(scoped, desk=('Home', self.profile['address'], 122)))
        self.assertFalse(win.desk_progress.approved)
        win.desk_progress.permission_checked(scoped)
        win.update_status(self.model.poll())
        self.assertFalse(win.admit_button.get_visible())
        self.assertNotEqual(win.header_badge.get_text(), _('Reconnected'))
        self.view['screens'] = self.view['screens'] + [dict(self.view['screens'][0],
            id='m-'+'a'*32, output='Android', label='Phone', x=3840)]
        self.view.update(online=[self.a, self.b], displays={self.a: {}, self.b: {}})
        self.model.data['status'].update(connection='connected', capture_ready=True)
        win.update_status(self.model.poll())
        self.assertFalse(win.desk_progress.approved)
        self.view.update(online=[self.a], displays={self.a: {}})
        win.update_status(self.model.poll())
        self.view.update(online=[self.a, self.b], displays={self.a: {}, self.b: {}})
        win.update_status(self.model.poll())
        self.assertEqual(win.header_badge.get_text(), _('Partly online'))
        self.assertIn('Phone', win.hero_title.get_text())
        self.assertIn('desktop', win.hero_description.get_text())
        self.assertNotIn(_('Desk reconnected. All devices are online.'), win.hero_description.get_text())
        self.assertEqual(self.model.actions, [])

    def test_while_retrying_client_names_host_without_offering_local_reset(self):
        p = dict(self.profile, address='192.168.1.10:42420')
        event = self.health.Incident('Home', 123, 'out', self.event.remote, self.event.local)
        data = self.model.poll()
        data['status'].update(connection='connecting', desk=None)
        monitor = self.health.DeskHealth()
        with mock.patch('desk_health.incident', side_effect=[event, None, None, None]):
            self.assertEqual(monitor.poll(data, p, self.b), (event, None))
            self.assertEqual(monitor.poll(data, p, self.b), (event, None))
            title, message = self.health.advice(p, self.b, data['status'], event)
            self.assertIn('Host', title)
            self.assertIn('Host', message)
            data['status']['connection'] = 'connected'
            self.assertEqual(monitor.poll(data, p, self.b), (None, None))

    def test_overview_and_layout_share_diagnosis_and_confirmation(self):
        win = self.window()
        state = dict(self.model.poll(), desk_health=(self.event, self.wifi))
        win.update_status(state)
        self.assertTrue(win.reconnect_button.get_visible())
        self.assertTrue(win.desks.network_row.get_visible())
        self.assertEqual(win.desks.network_label.get_text(), win.hero_description.get_text())
        with mock.patch.object(win, 'confirm', return_value=False), mock.patch('desk_health.reconnect') as repair:
            win.reconnect_button.clicked()
            repair.assert_not_called()
        with mock.patch.object(win, 'confirm', return_value=True), mock.patch('desk_health.reconnect') as repair:
            win.desks.reconnect.clicked()
            pump(lambda: not win.busy)
            repair.assert_called_once()
        self.assertNotEqual(win.notice_label.get_text(), _('Desk reconnected. All devices are online.'))
        self.view.update(online=[self.a, self.b], displays={self.a: {}, self.b: {}})
        self.model.data['status'].update(connection='connected', capture_ready=True)
        win.update_status(self.model.poll())
        self.assertEqual(win.notice_label.get_text(), _('Desk reconnected. All devices are online.'))
        self.assertFalse(win.reconnect_button.get_visible())
        self.assertFalse(win.desks.network_row.get_visible())
        self.assertEqual(read_private(self.path), self.raw)
        self.assertEqual(self.model.actions, [])
        win.update_status(state)
        self.assertFalse(win.notice_revealer.get_reveal_child())

    def test_stopped_desk_starts_without_rewriting_layout(self):
        self.model.data.update(status=None)
        self.model.data['service']['ActiveState'] = 'inactive'
        win = self.window()
        self.assertEqual(win.desks.apply.get_label(), _('Start sharing'))
        self.assertTrue(win.desks.apply.get_sensitive())
        self.assertEqual(self.model.actions, [])
        win.desks.apply.clicked()
        pump(lambda: not win.busy)
        self.assertEqual(self.model.actions, [('running', True)])
        self.assertEqual(read_private(self.path), self.raw)

    def test_phone_and_pairing_are_not_misdiagnosed_as_wifi(self):
        win = self.window()
        self.model.data['status'].update(reason='authentication_failed', desk=None)
        win.update_status(self.model.poll())
        self.assertEqual(win.hero_title.get_text(), _('Pairing verification failed'))
        self.assertFalse(win.reconnect_button.get_visible())
        self.view.update(online=[self.a, self.b], displays={self.a: {}, self.b: {}},
                         screens=self.view['screens'] + [dict(id='m-'+'0'*32, label='Tablet', output='Android',
                                                             x=3840, y=0, width=800, height=1200)],
                         phones={'m-'+'0'*32: ('offline', 0, 0)})
        self.model.data['status'].update(reason=None, desk=self.view, connection='connected')
        win.update_status(self.model.poll())
        self.assertIn('Tablet', win.hero_title.get_text())
        self.assertFalse(win.reconnect_button.get_visible())


class DesktopCombinationTests(unittest.TestCase):
    def test_screen_groups_on_every_side(self):
        from itertools import product
        from desk import group, arrange, validate_map, reorder, device_groups, SIDES, seams
        types = routes = 0
        for pcs in range(1, 4):
            for counts in product((1, 2), repeat=pcs):
                for android in range(3):
                    types += 1
                    for portrait in (True, False):
                        groups = []
                        for i, count in enumerate(counts):
                            outputs = {'eDP-1': dict(x=0, y=0, width=1920, height=1200)}
                            if count == 2:
                                outputs['DP-1'] = dict(x=-1490, y=-530, width=1489, height=2648)
                            groups.append(group(str(i)*64, 'Laptop', outputs))
                        for i in range(android):
                            w, h = ((354, 780), (820, 1200))[i]
                            if not portrait:
                                w, h = h, w
                            groups.append(group('m-'+str(i)*32, 'Android', {'Android': dict(x=0, y=0, width=w, height=h)}))
                        if len(groups) == 1:
                            with self.assertRaises(ValueError):
                                validate_map(groups[0])
                            continue
                        result = arrange(groups)
                        validate_map(result)
                        for item in groups:
                            for anchor in groups:
                                if item is anchor:
                                    continue
                                for side in SIDES:
                                    updated = reorder(result, item[0]['id'], anchor[0]['id'], side)
                                    validate_map(updated)
                                    self.assertTrue(any({left['id'], right['id']} == {item[0]['id'], anchor[0]['id']}
                                                        for left, _, right, _, _ in seams(updated)))
                                    for key, displays in device_groups(updated).items():
                                        before = device_groups(result)[key]
                                        self.assertEqual(len(set((a['x']-b['x'], a['y']-b['y'])
                                                                 for a, b in zip(displays, before))), 1)
                                    routes += 1
        self.assertEqual(types, 42)
        self.assertEqual(routes, 3200)

    def test_detect_rotation_does_not_move_an_absent_computer(self):
        from desk import fit_detected, validate_map
        phone = 'm-' + 'c'*32
        def tile(key, x, w):
            return dict(id=key, label='screen', x=x, y=0, width=w, height=128,
                        output='Android' if key == phone else 'eDP-1')
        screens = [tile('a'*64, 0, 128), tile(phone, 128, 64), tile('b'*64, 192, 64)]
        validate_map(screens)
        preview = fit_detected(screens, {}, {phone: ('reposition', 128, 64)})
        self.assertIn(screens[0], preview)
        self.assertIn(screens[2], preview)
        self.assertEqual(next(s['width'] for s in preview if s['id'] == phone), 128)

    def test_reordered_member_preview_retains_wire_order(self):
        from desk import ordered_positions
        a = dict(id='a', output='eDP-1', x=0, y=0)
        b = dict(id='b', output='eDP-1', x=1920, y=0)
        self.assertEqual(ordered_positions([a, b], [dict(b, x=0), dict(a, x=1920)]), [[1920, 0], [0, 0]])
        self.assertIsNone(ordered_positions([a, b], [a, a]))
        self.assertIsNone(ordered_positions([a, b], [dict(b, output='DP-2'), a]))

    def test_mobile_screen_split_and_blank_gaps(self):
        from desk import seams, validate_map, snap, fit_detected
        def screen(key, x, y, width, height):
            return dict(id=key, label='Screen', output='Android' if key.startswith('m-') else 'eDP-1',
                        x=x, y=y, width=width, height=height)
        key = 'm-'+'f'*32
        a, b, phone = screen('a'*64, 0, 0, 2048, 1280), screen('b'*64, 128, 1280, 1920, 1200), screen(key, 2048, 890, 354, 780)
        screens = [a, b, phone]
        validate_map(screens)
        self.assertEqual(len(list(seams(screens))), 3)
        for dx in (-1, 1):
            with self.assertRaises(ValueError):
                validate_map([a, b, dict(phone, x=phone['x']+dx)])
        new = snap(screens, key, 1, 0)
        self.assertEqual(new[-1]['x'], 2048)
        self.assertEqual(screens, [a, b, phone])
        turned = fit_detected(screens, {}, {key: ('ready', 2800, 1272)})
        validate_map(turned)
        self.assertEqual(turned[-1]['width'], 780)
        self.assertEqual(turned[-1]['x'], 2048)

    def test_shared_desk_preview_and_switch(self):
        from desk import validate
        from phone import save_private
        model = FakeModel()
        self.addCleanup(model.directory.cleanup)
        config = model.data['config']
        a, b = [config[k]['fingerprint'] for k in ('identity', 'peer')]
        screens = [dict(id=k, label=name, x=1920*i, y=0, width=1920, height=1200, output='eDP-1')
                   for i, (k, name) in enumerate(((a, 'Desktop'), (b, 'Laptop')))]
        profile = dict(name='Home', hub=a, members=[a, b], screens=screens, android={}, address='0.0.0.0:42420')
        doc = dict(version=1, selected='Home', profiles=[profile])
        validate(doc)
        path = model.config.with_name('desks.json')
        raw = save_private(path, None, doc)
        model.data['status'].update(desk=dict(screens=screens, token='current', revision=7,
                                               displays={}, phones={}, online=[a,b], shared_edit=True))
        with mock.patch('app.Window.setup_tray'):
            win = Window(None, model)
        self.addCleanup(win.destroy)
        pump(lambda: win.info is not None and not win.busy)
        panel = win.desks
        self.assertTrue(panel.box.get_visible())
        self.assertFalse(panel.original.get_visible())
        self.assertEqual(win.overview_canvas.desk[0], screens)
        panel.side.set_active_id('left')
        panel.move()
        self.assertTrue(panel.dirty)
        self.assertEqual(model.actions, [])
        self.assertEqual(panel.canvas.screens[1]['x'], -1920)
        self.assertEqual(read_private(path), raw)
        panel.discard()
        self.assertEqual(panel.canvas.screens, screens)
        panel.selector.set_active_id('')
        self.assertFalse(panel.box.get_visible())
        self.assertTrue(panel.apply.get_sensitive())
        self.assertEqual(model.actions, [])
        panel.discard()
        panel.side.set_active_id('bottom')
        panel.move()
        model.rpc = mock.Mock(return_value={})
        panel.commit()
        pump(lambda: not win.busy)
        self.assertEqual(model.rpc.call_args.args[0], dict(command='arrange_desk',revision=7,expected='current',
                                                          positions=[[0,0],[0,1200]]))
        self.assertEqual(model.actions, [])


if __name__ == '__main__':
    unittest.main(verbosity=2)
