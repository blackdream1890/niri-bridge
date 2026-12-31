# SPDX-License-Identifier: GPL-3.0-or-later
"""Plan a desk without modifying the saved desks, credentials or sharing state."""
import copy
from i18n import _
from model import phone_peer


def groups(screens):
    result = {}
    for screen in screens:
        result.setdefault(screen['id'], []).append(screen)
    return result


def device_type(screen):
    if screen['output'] != 'Android':
        return _('Computer')
    if min(screen['width'], screen['height']) > 500:
        return _('Tablet')
    return _('Phone')


def catalogue(document, me, phone=None):
    """A mobile screen received from another host confers no local binding."""
    desktops, receivers, shapes = {}, {}, {}
    profiles = sorted(document['profiles'], key=lambda p: p['name'] != document['selected'])
    for p in profiles:
        for key, group in groups(p['screens']).items():
            if key in p['members']:
                desktops.setdefault(key, group)
            elif p['hub'] == me and key in p['android']:
                receivers.setdefault(key, p['android'][key])
                shapes.setdefault(key, group)
    if phone and phone.get('lan') and phone.get('fingerprint'):
        ip, pin = phone_peer(phone['lan'], phone['fingerprint'])
        key = 'm-' + pin[:32]
        if key not in receivers:
            receivers[key] = dict(address=ip, pin=pin, native_buttons=False)
            shapes[key] = [dict(id=key, label=_('Phone'), output='Android', x=0, y=0, width=354, height=780)]
    return copy.deepcopy((desktops, receivers, shapes))


def exact_match(document, host, computers, receivers):
    # Match by identity, not display label, transport address or screen count.
    matches = [p for p in document['profiles'] if p['hub'] == host and set(p['members']) == set(computers)
               and set(p['android']) == set(receivers)]
    current = next((p for p in matches if p['name'] == document['selected']), None)
    if current:
        return current
    return matches[0] if len(matches) == 1 else None


def geometry(rows):
    """Ignore translation, but preserve each computer's internal monitor layout."""
    x = min(s['x'] for s in rows)
    y = min(s['y'] for s in rows)
    return sorted((s['output'], s['width'], s['height'], s['x'] - x, s['y'] - y) for s in rows)


def propose(document, host, participants, trusted, desktops, mobiles, shapes, arrange, validate_map, detected=None):
    chosen = set(participants)
    computers = chosen & set(desktops)
    android = chosen & set(mobiles)
    if (host not in computers or chosen != computers | android
            or not computers <= set(trusted) | {host} or not android <= set(shapes)):
        raise ValueError(_('Review the selected devices and their pairings.'))
    if len(chosen) < 2:
        raise ValueError(_('Select another computer, phone or tablet.'))
    if len(computers) > 12 or len(android) > 8:
        raise ValueError(_('A desk supports up to 12 computers and 8 Android devices.'))
    if len({mobiles[key]['address'] for key in android}) != len(android):
        raise ValueError(_('Two Android devices have the same address. Check their addresses first.'))
    saved = exact_match(document, host, computers, android)
    current = saved or next((p for p in document['profiles'] if p['name'] == document['selected']), None)
    available = desktops | shapes
    if saved and detected is not None:
        for key, group in groups(saved['screens']).items():
            if key not in detected:
                available[key] = group
    order = [k for k in available if k in chosen]
    order.sort(key=lambda k: (k != host, k in android))
    # Removing a device need not move the other screens. A gap, however,
    # must be closed before the preview can have usable crossing edges.
    layout = []
    if current:
        layout = [s for s in current['screens'] if s['id'] in chosen]
        existing = groups(layout)
        if set(existing) != chosen or any(geometry(existing[k]) != geometry(available[k]) for k in order):
            layout = []
    try:
        validate_map(layout)
    except ValueError:
        layout = arrange([available[k] for k in order])
        validate_map(layout)
    if saved and all(saved['android'][k] == mobiles[k] for k in android):
        return copy.deepcopy(dict(saved, screens=layout))
    labels = [available[k][0]['label'] for k in order]
    base = ' + '.join(labels)
    if len(base.encode()) > 110:
        base = _('Desk with {count} devices').format(count=len(chosen))
    taken = {p['name'] for p in document['profiles']}
    title = base
    n = 1
    while title in taken:
        n += 1
        title = f'{base} ({n})'
    return copy.deepcopy(dict(name=title, hub=host, members=sorted(computers),
                              android={key: mobiles[key] for key in order if key in android},
                              screens=layout, address='0.0.0.0:42420', shared_edit=False))


def accept_preview(document, profile, me, trusted):
    """A remote preview is only allowed to join a pre-paired roster."""
    if me not in profile['members'] or not set(profile['members']) <= set(trusted) | {me}:
        raise ValueError(_('Pair with the other computers on this desk first.'))
    if profile['hub'] != me and profile['android']:
        raise ValueError(_('Review the selected devices and their pairings.'))
    doc = copy.deepcopy(document)
    prior = next((p for p in doc['profiles'] if p['name'] == profile['name']), None)
    if prior:
        if (prior['hub'] != profile['hub'] or set(prior['members']) != set(profile['members'])
                or set(groups(prior['screens'])) != set(groups(profile['screens']))):
            raise ValueError(_('A different group uses this desk name. Rename it before joining.'))
        doc['profiles'][doc['profiles'].index(prior)] = copy.deepcopy(profile)
    else:
        if len(doc['profiles']) >= 32:
            raise ValueError(_('Remove an unused desk first.'))
        doc['profiles'].append(copy.deepcopy(profile))
    return doc
