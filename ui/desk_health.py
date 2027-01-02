# SPDX-License-Identifier: GPL-3.0-or-later
"""Passive IPv4 desk diagnostics. Never probe a peer or change a saved network."""
from dataclasses import dataclass
import ipaddress
import json
import os
from pathlib import Path
import re
import socket
import subprocess
import sys
import time

from i18n import _
from model import OperationError, lan_peer_address, split_endpoint

NMCLI = '/usr/bin/nmcli'
RETRY_REASONS = (None, 'connection_failed', 'desk_interrupted', 'desk_network_down',
                 'desk_unreachable', 'desk_timeout', 'desk_refused')


@dataclass(frozen=True)
class Incident:
    desk: str
    pid: int
    direction: str
    local: str
    remote: str


def _endpoint(value):
    ip, port = value.split(':')
    return socket.inet_ntoa(int(ip, 16).to_bytes(4, sys.byteorder)), int(port, 16)


def stalled_socket(rows, owned, target, host):
    """Linux SYN_RECV entries have no inode. Match their owning listener first."""
    listening, incoming = set(), {}
    for line in rows:
        fields = line.split()
        if len(fields) < 10 or fields[3] not in ('0A', '02', '03'):
            continue
        local, port = _endpoint(fields[1])
        remote, dest = _endpoint(fields[2])
        retries = int(fields[6], 16)
        if host and port == target[1]:
            if fields[3] == '0A' and fields[9] in owned and (local, port) == target:
                listening.add(port)
            elif fields[3] == '03' and target[0] in ('0.0.0.0', local):
                incoming.setdefault((local, remote), {})[dest] = retries
        elif (not host and fields[3] == '02' and retries and fields[9] in owned
              and (remote, dest) == target):
            return local, remote
    if listening:
        for addresses, attempts in incoming.items():
            if max(attempts.values()) >= 2 or (len(attempts) > 1 and any(attempts.values())):
                return addresses
    return None


def context_key(data, profile, identity):
    status = data.get('status') or {}
    pid = status.get('pid')
    if (not profile or data.get('unmanaged') or data.get('service', {}).get('ActiveState') != 'active'
            or identity not in profile['members'] or type(pid) is not int or pid <= 0 or str(pid) != data['service'].get('MainPID')
            or status.get('peer_name') != profile['name'] or not status.get('local_unlocked')
            or status.get('role') != 'local' or status.get('configuring')
            or status.get('reason') not in RETRY_REASONS):
        return None
    host = identity == profile['hub']
    view = status.get('desk') or {}
    if host:
        # Half-open sockets are unauthenticated. Never suggest resetting a
        # network when a second computer is already using the desk.
        if (not view or screens_changed(view) or set(view.get('displays', {})) != {identity}
                or set(view.get('online', [])) != {identity}
                or not set(profile['members']) - {identity}):
            return None
    elif view or status.get('connection') != 'connecting':
        return None
    return (profile['name'], identity, profile['hub'], profile['address'],
            tuple(sorted(profile['members'])), pid, status.get('config_path'))


def waiting_members(data, profile, identity):
    """Only missing, invited computers on this running host, never an IP guess."""
    status = data.get('status') or {}
    view = status.get('desk') or {}
    service = data.get('service', {})
    pid = status.get('pid')
    if (not profile or profile['hub'] != identity or data.get('unmanaged')
            or status.get('peer_name') != profile['name'] or not status.get('local_unlocked')
            or status.get('configuring') or status.get('reason') or status.get('role') != 'local'
            or service.get('ActiveState') != 'active' or type(pid) is not int or pid <= 0
            or str(pid) != service.get('MainPID') or identity not in view.get('online', [])):
        return set()
    return set(profile['members']) - set(view.get('displays', {})) - set(view['online'])


def incident(data, profile, identity):
    key = context_key(data, profile, identity)
    if not key:
        return None
    host = identity == profile['hub']
    pid = data['status']['pid']
    try:
        owned = set()
        for file in Path(f'/proc/{pid}/fd').iterdir():
            try:
                link = os.readlink(file)
            except FileNotFoundError:
                continue
            if link.startswith('socket:['):
                owned.add(link[8:-1])
        with open('/proc/net/tcp', encoding='ascii') as rows:
            pair = stalled_socket(rows, owned, split_endpoint(profile['address']), host)
        if pair:
            return Incident(profile['name'], pid, 'in' if host else 'out', *pair)
    except (OSError, ValueError, OverflowError):
        pass
    return None


def _query(*args):
    return subprocess.check_output(args, env=dict(os.environ, LC_ALL='C'), text=True,
                                   stderr=subprocess.DEVNULL, timeout=2).strip()


def wifi_for(event):
    """Only offer a reconnect on the actual, directly attached Wi-Fi link."""
    try:
        remote = lan_peer_address(event.remote)
        route, = json.loads(_query('/usr/bin/ip', '-j', '-4', 'route', 'get', remote))
        interface = route['dev']
        if ('gateway' in route or route.get('type', 'unicast') != 'unicast'
                or route.get('prefsrc') != lan_peer_address(event.local)
                or not re.fullmatch(r'[a-zA-Z0-9][a-zA-Z0-9_.-]{0,14}', interface)):
            return None
        kind, state, uuid = _query(NMCLI, '-g', 'GENERAL.TYPE,GENERAL.STATE,GENERAL.CON-UUID',
                                   'device', 'show', interface).splitlines()
        if (kind == 'wifi' and state.split(' ', 1)[0] == '100'
                and re.fullmatch(r'[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}', uuid)):
            return interface, uuid
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError, OperationError):
        pass
    return None


def local_networks():
    """Read only physical interfaces. Virtual, point-to-point and default routes don't count."""
    try:
        devices = json.loads(_query('/usr/bin/ip', '-j', '-4', 'address', 'show', 'up'))
        return {ipaddress.IPv4Interface((a['local'], a['prefixlen']))
                for link in devices if 'LOWER_UP' in link['flags'] and 'POINTOPOINT' not in link['flags']
                and re.fullmatch(r'[a-zA-Z0-9][a-zA-Z0-9_.-]{0,14}', link['ifname'])
                and (Path('/sys/class/net') / link['ifname'] / 'device').exists()
                for a in link.get('addr_info', []) if 8 <= a['prefixlen'] <= 30}
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError):
        return set()


def local_for_host(address, interfaces):
    """Only show an address if one physical LAN can reach this saved host."""
    if not address:
        return None
    host = ipaddress.IPv4Address(address)
    matches = [i.ip for i in interfaces if host in i.network
               and host not in (i.network.network_address, i.network.broadcast_address)]
    if len(matches) == 1 and all(host != i.ip for i in interfaces):
        return str(matches[0])
    return None


def suggestion(profiles, current, me, interfaces):
    # A subnet match can suggest a preview, never establish identity or start sharing.
    def match(p):
        return local_for_host(split_endpoint(p['address'])[0], interfaces)
    if not current or (current['hub'] != me and match(current)):
        return None
    matches = [p for p in profiles if me in p['members'] and p['hub'] != me and match(p)
               and len(p['members']) == len(current['members'])]
    if current['hub'] == me:
        # A travelling host may become a member. Never suggest adding a
        # different computer or Android receiver just because counts match.
        roster = {s['id'] for s in current['screens']}
        matches = [p for p in matches if set(p['members']) == set(current['members'])
                   and {s['id'] for s in p['screens']} == roster]
    return matches[0]['name'] if len(matches) == 1 else None


def captions(screens, view, active, identity):
    if not active:
        return {s['id']: _('Paused') for s in screens}
    if not view:
        return {s['id']: _('This computer') if s['id'] == identity else _('Not connected') for s in screens}
    states = {'pairing': _('Confirm on the phone'), 'locked': _('Locked'),
              'accessibility': _('Permission required'), 'unpaired': _('Verify pairing'),
              'reposition': _('Display changed'), 'offline': _('Offline')}
    result = {key: states.get(item[0], _('Offline')) for key, item in view['phones'].items()
              if item[0] != 'ready'}
    for key in set(view['displays']) - set(view['online']):
        result[key] = _('Display changed')
    return result


class DeskProgress:
    """Track verified membership on the GTK thread, independently of polling frequency."""
    def __init__(self):
        self.reset(None)

    def reset(self, key):
        self.key = key
        self.scope = None
        self.seen = set()
        self.pending = set()
        self.restored = set()
        self.approved = set()
        self.until = 0

    def permission_checked(self, prepared):
        scope = prepared.get('desk')
        if scope and scope == self.scope:
            self.approved.add(prepared['fingerprint'])

    def update(self, data, profile, me):
        status = data.get('status') or {}
        service = data.get('service', {})
        pid = status.get('pid')
        if (not profile or data.get('unmanaged') or service.get('ActiveState') != 'active'
                or not status.get('local_unlocked') or status.get('configuring')
                or status.get('reason') == 'config_changed' or status.get('peer_name') != profile['name']
                or type(pid) is not int or pid <= 0 or str(pid) != service.get('MainPID')):
            if self.key is not None:
                self.reset(None)
            return
        key = (pid, status.get('config_path'), me, profile['hub'], profile['address'],
               profile['name'], frozenset(profile['members']))
        if key != self.key:
            self.reset(key)
        self.scope = (profile['name'], profile['address'], pid)
        view = status.get('desk') or {}
        # A member only owns the link to the host. It cannot determine why
        # other computers or mobile receivers have left the desk.
        peers = set(profile['members']) - {me} if me == profile['hub'] else {profile['hub']}
        online = peers.intersection(view.get('online', []))
        self.approved.difference_update(online)
        self.seen.update(online)
        self.pending.update(self.seen - online)
        if (me != profile['hub'] and status.get('desk_failures', 0) > 0
                and status.get('reason') in RETRY_REASONS):
            self.pending.add(profile['hub'])
        now = time.monotonic()
        if now >= self.until or not self.restored <= online:
            self.restored.clear()
        recovered = self.pending & online
        if (recovered and status.get('connection') == 'connected'
                and status.get('capture_ready') and not status.get('reason')):
            self.pending -= recovered
            self.restored = recovered
            self.until = now + 6


class DeskHealth:
    """The UI has at most one background poll in flight. Never block GTK."""
    def __init__(self):
        self.key = self.previous = self.wifi = None
        self.next_check = 0
        self.retry_until = 0
        self.networks = set()
        self.next_network_check = 0

    def preview(self, data, profiles, profile, identity):
        if not context_key(data, profile, identity):
            return None
        if identity == profile['hub']:
            status = data['status']
            view = status['desk']
            if (status.get('connection') != 'waiting' or set(view.get('online', [])) != {identity}
                    or any(item[0] != 'offline' for item in view.get('phones', {}).values())):
                return None
        now = time.monotonic()
        if now >= self.next_network_check:
            self.networks = local_networks()
            self.next_network_check = now + 10
        return suggestion(profiles, profile, identity, self.networks)


    def poll(self, data, profile, identity):
        key = context_key(data, profile, identity)
        if self.key != key:
            self.key, self.previous, self.wifi = key, None, None
            self.retry_until = self.next_check = 0
        current = incident(data, profile, identity) if key else None
        now = time.monotonic()
        # Keep only a client's hint between attempts on the same live desk.
        # An action on the host always requires current socket evidence.
        if current and current.direction == 'out':
            self.retry_until = now + 3
        elif not current and self.previous and self.previous.direction == 'out' and now < self.retry_until:
            current = self.previous
        if current != self.previous:
            self.previous, self.wifi, self.next_check = current, None, 0
        if current and current.direction == 'in' and now >= self.next_check:
            self.wifi = wifi_for(current)
            self.next_check = time.monotonic() + 5
        return current, self.wifi


def reconnect(model, profile, identity, event, wifi):
    # Recheck the session, actual failed handshake, route and active UUID after
    # the confirmation dialog. Never disconnect first, edit a profile or use sudo.
    if (not wifi or not event or event.direction != 'in'
            or incident(model.poll(), profile, identity) != event or wifi_for(event) != wifi):
        raise OperationError('desk_network_changed')
    interface, uuid = wifi
    try:
        subprocess.run([NMCLI, '--wait', '15', 'connection', 'up', 'uuid', uuid, 'ifname', interface],
                       check=True, capture_output=True, timeout=18, stdin=subprocess.DEVNULL)
    except (OSError, subprocess.SubprocessError) as exc:
        raise OperationError('desk_reconnect_failed') from exc


def screens_changed(view):
    return bool(view and (set(view.get('displays', {})) - set(view.get('online', []))
                          or any(v[0] == 'reposition' for v in view.get('phones', {}).values())))


def advice(profile, me, status, event, progress=None):
    """Prefer observed network failures to guesses about offline screens."""
    view = status.get('desk') or {}
    screens = view.get('screens') or profile['screens']
    names = {s['id']: s['label'] for s in screens}
    host = names.get(profile['hub'], _('Host computer'))
    if screens_changed(view):
        return _('Review screen connections'), _('Screens changed. Use detected screens to update the layout.')
    reason = status.get('reason')
    if not view and me != profile['hub'] and reason in RETRY_REASONS and (reason or event):
        if reason == 'desk_network_down':
            return _('No local network route'), _('Check this computer’s LAN connection. Sharing will retry automatically.')
        if reason == 'desk_unreachable':
            return (_('Cannot reach {host}').format(host=host),
                    _('Check that both computers are on the same LAN. Reconnection is automatic.'))
        if reason == 'desk_refused':
            return (_('{host} refused the connection').format(host=host),
                    _('Start sharing on {host} and check port {port}.').format(
                        host=host, port=split_endpoint(profile['address'])[1]))
        if reason == 'desk_interrupted':
            return (_('Lost connection to {host}').format(host=host),
                    _('Reconnecting automatically. Your pairing and layout are saved.'))
        if event or reason == 'desk_timeout':
            return (_('No reply from {host}').format(host=host),
                    _('Check that {host} is awake and sharing. No need to repeat a previous LAN approval.').format(host=host))
        return (_('Connecting to {host}').format(host=host),
                _('Check that {host} is sharing this desk. Reconnection is automatic.').format(host=host))
    if event and event.direction == 'in':
        return (_('An incoming connection is incomplete'),
                _('The sender is not yet verified. Check sharing on the other computer before reconnecting this network.'))
    if not view and me == profile['hub']:
        return _('Waiting for desk devices'), _('Checking the local session and input devices…')
    if not view:
        return (_('Waiting for desk devices'),
                _('Start this desk on {host} and check its LAN address.').format(host=host))
    absent_pcs = set(profile['members']) - set(view['online'])
    if progress and absent_pcs and absent_pcs <= progress.approved:
        return (_('Waiting for {devices}').format(devices=', '.join(names[k] for k in names if k in absent_pcs)),
                _('LAN access was approved. Check the desk on the other computer. An address change may require a new rule.'))
    if progress and absent_pcs and absent_pcs <= progress.pending:
        return (_('Disconnected · {devices}').format(devices=', '.join(names[k] for k in names if k in absent_pcs)),
                _('Waiting for automatic reconnection. If the address changed, check Devices & pairing.'))
    for state, message in (
            ('pairing', _('Confirm the connection on {device}.')),
            ('locked', _('Unlock {device} and start sharing there.')),
            ('accessibility', _('Enable NiriBridge accessibility on {device}.')),
            ('unpaired', _('Verify the saved identity of {device} on {host}.'))):
        for key, info in view['phones'].items():
            if info[0] == state:
                return _('Android needs attention'), message.format(device=names.get(key, _('Android')), host=host)
    missing = [names[k] for k in names if k != me and k not in view['online']]
    if missing:
        absent = _('Offline · {devices}').format(devices=', '.join(missing[:2]))
        if len(missing) > 2:
            absent += _(' + {count} more').format(count=len(missing)-2)
        if set(profile['members']) - set(view['online']):
            return absent, _('Unlock the missing computers and start the same desk. Reconnection is automatic.')
        return absent, _('Unlock the Android device and start LAN sharing. If already started, check the address on {host}.').format(host=host)
    return None
