/// Who is behind an offer: the code of the dexd that signed it, and the name this phone's owner gave it. A name is never one
/// that the other person chose, and it changes nothing about how a swap is checked.
library;

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'swaps.dart';

class Person {
  const Person(this.code, this.name, this.swapsDone);

  Person.fromJson(Map<String, dynamic> j) : this(j['code'] as String, j['name'] as String?, (j['swaps_done'] as num).toInt());

  static Person? maybe(Object? j) => j is Map<String, dynamic> ? Person.fromJson(j) : null;

  final String code;
  final String? name;
  final int swapsDone;

  /// "Kay ✓", or the code.
  String get label => name == null ? code : '$name ✓';

  /// With the swaps done with them, if any.
  String get text => swapsDone == 0 ? label : '$label · $swapsDone ${swapsDone == 1 ? 'swap' : 'swaps'} with you';
  String get spoken => text.replaceFirst(' ✓', ', saved');
}

/// Asks for a name for the dexd with this code, and saves it. The person as saved, or null.
Future<Person?> askName(BuildContext context, String code, {String name = '', SwapCall call = callSwaps}) =>
    showDialog<Person>(context: context, builder: (_) => _NameDialog(code: code, name: name, call: call));

class _NameDialog extends StatefulWidget {
  const _NameDialog({required this.code, required this.name, required this.call});

  /// Empty: asked for too.
  final String code;
  final String name;
  final SwapCall call;

  @override
  State<_NameDialog> createState() => _NameDialogState();
}

class _NameDialogState extends State<_NameDialog> {
  late final _code = TextEditingController(text: widget.code);
  late final _name = TextEditingController(text: widget.name);
  SwapError? _error;
  bool _busy = false;

  @override
  void dispose() {
    _code.dispose();
    _name.dispose();
    super.dispose();
  }

  Future<void> _save() async {
    setState(() => _busy = true);
    try {
      final saved = Person.fromJson(await widget.call('people.save', {'code': _code.text, 'name': _name.text}) as Map<String, dynamic>);
      if (mounted) Navigator.pop(context, saved);
    } on SwapError catch (e) {
      if (mounted) {
        setState(() {
          _busy = false;
          _error = e;
        });
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    return AlertDialog(
      title: Text(widget.name.isEmpty ? 'Save this person' : 'Rename ${widget.name}'),
      scrollable: true,
      content: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          if (widget.code.isNotEmpty)
            Text(widget.code, style: theme.textTheme.titleMedium)
          else
            TextField(
              controller: _code,
              autofocus: true,
              autocorrect: false,
              enableSuggestions: false,
              textCapitalization: TextCapitalization.characters,
              decoration: const InputDecoration(labelText: 'Their code', hintText: 'K7QF-2M9X-4TRB-8WHC'),
            ),
          TextField(
            controller: _name,
            autofocus: widget.code.isNotEmpty,
            maxLength: 40,
            textCapitalization: TextCapitalization.words,
            decoration: const InputDecoration(labelText: 'Name', helperText: 'Only you see it.'),
          ),
          if (widget.name.isEmpty) ...[
            const SizedBox(height: 8),
            Text('Save it only if they gave you this code themselves, so that you know it is really them.', style: theme.textTheme.bodySmall),
          ],
          if (_error != null) Padding(padding: const EdgeInsets.only(top: 8), child: Text(_error!.message, style: TextStyle(color: theme.colorScheme.error))),
        ],
      ),
      actions: [
        TextButton(onPressed: () => Navigator.pop(context), child: const Text('Cancel')),
        FilledButton(onPressed: _busy ? null : _save, child: const Text('Save')),
      ],
    );
  }
}

/// Your own code, the people you know, and the backup of your ID.
class PeoplePage extends StatefulWidget {
  const PeoplePage({super.key, this.call = callSwaps});

  final SwapCall call;

  @override
  State<PeoplePage> createState() => _PeoplePageState();
}

class _PeoplePageState extends State<PeoplePage> {
  String? _code;
  bool _onlySaved = false;
  List<Person>? _people;
  SwapError? _error;

  @override
  void initState() {
    super.initState();
    _load();
  }

  Future<void> _load() => _ask('people.list');

  /// Every question here but the backup's answers with the whole list, or is followed by it.
  Future<void> _ask(String method, [Map<String, dynamic> params = const {}]) async {
    try {
      final v = await widget.call(method, params) as Map<String, dynamic>;
      if (!mounted) return;
      setState(() {
        _error = null;
        _code = v['code'] as String?;
        _onlySaved = v['only_saved'] as bool;
        _people = [for (final p in (v['people'] as List).cast<Map<String, dynamic>>()) Person.fromJson(p)];
      });
    } on SwapError catch (e) {
      if (mounted) setState(() => _error = e);
    }
  }

  void _say(String text) => ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(text)));

  Future<void> _copy(String text, String said) async {
    await Clipboard.setData(ClipboardData(text: text));
    if (mounted) _say(said);
  }

  Future<void> _name([Person? p]) async {
    final saved = await askName(context, p?.code ?? '', name: p?.name ?? '', call: widget.call);
    if (saved != null && mounted) await _load();
  }

  Future<void> _remove(Person p) async {
    try {
      await widget.call('people.remove', {'code': p.code});
    } on SwapError catch (e) {
      if (mounted) _say('$e');
    }
    await _load();
  }

  Future<void> _backup() async {
    final text = await showDialog<String>(context: context, builder: (_) => _IdDialog(call: widget.call, restore: false));
    if (text == null || !mounted) return;
    await showDialog<void>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: const Text('Your ID backup'),
        scrollable: true,
        content: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            const Text('Keep this text somewhere other than this phone, such as a password manager. It works only with the password you chose.'),
            const SizedBox(height: 12),
            SelectableText(text, style: Theme.of(ctx).textTheme.bodySmall),
          ],
        ),
        actions: [
          TextButton(onPressed: () => Navigator.pop(ctx), child: const Text('Close')),
          FilledButton(
            onPressed: () {
              Navigator.pop(ctx);
              _copy(text, 'Backup copied.');
            },
            child: const Text('Copy'),
          ),
        ],
      ),
    );
  }

  Future<void> _restore() async {
    final code = await showDialog<String>(context: context, builder: (_) => _IdDialog(call: widget.call, restore: true));
    if (code == null || !mounted) return;
    _say('Your ID is now $code.');
    await _load();
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final grey = theme.textTheme.bodySmall?.copyWith(color: theme.colorScheme.onSurfaceVariant);
    final people = _people;
    Widget title(String text) => Padding(padding: const EdgeInsets.only(top: 20, bottom: 8), child: Text(text, style: theme.textTheme.titleMedium));
    return Scaffold(
      appBar: AppBar(title: const Text('People')),
      body: SafeArea(
        child: ListView(
          padding: const EdgeInsets.fromLTRB(16, 0, 16, 24),
          children: [
            if (_error != null) Padding(padding: const EdgeInsets.only(top: 8), child: Text('$_error', style: TextStyle(color: theme.colorScheme.error))),
            title('Your code'),
            Card(
              margin: EdgeInsets.zero,
              child: ListTile(
                title: FittedBox(
                  fit: BoxFit.scaleDown,
                  alignment: Alignment.centerLeft,
                  child: Text(_code ?? '…', style: theme.textTheme.titleLarge?.copyWith(fontWeight: FontWeight.w700)),
                ),
                subtitle: const Text('Give it to people who swap with you. It says which offers are yours, and holds no secret.'),
                trailing: IconButton(icon: const Icon(Icons.copy_rounded), tooltip: 'Copy your code', onPressed: _code == null ? null : () => _copy(_code!, 'Code copied.')),
              ),
            ),
            title('People you know'),
            if (people != null && people.isEmpty) Text('You have not saved anyone yet.', style: grey),
            for (final p in people ?? const <Person>[])
              ListTile(
                contentPadding: EdgeInsets.zero,
                title: Text(p.text, semanticsLabel: p.spoken),
                subtitle: Text(p.name == null ? 'Not saved' : p.code),
                trailing: p.name == null
                    ? TextButton(onPressed: () => _name(p), child: const Text('Save'))
                    : PopupMenuButton<void>(
                        tooltip: 'Change ${p.name}',
                        itemBuilder: (_) => [
                          PopupMenuItem(onTap: () => _name(p), child: const Text('Rename')),
                          PopupMenuItem(onTap: () => _remove(p), child: const Text('Remove')),
                        ],
                      ),
              ),
            Align(
              alignment: Alignment.centerLeft,
              child: TextButton.icon(onPressed: _name, icon: const Icon(Icons.person_add_alt_rounded), label: const Text('Save someone')),
            ),
            SwitchListTile(
              contentPadding: EdgeInsets.zero,
              title: const Text('Only offers from people I saved'),
              subtitle: const Text('Anyone can still take the offers you make.'),
              value: _onlySaved,
              onChanged: people == null ? null : (on) => _ask('people.only_saved', {'enabled': on}),
            ),
            Text('Your coins are protected in every swap, with a stranger or a friend.', style: grey),
            title('Keep your ID'),
            Text('Your recovery words bring back your coins, but not your ID. Without a backup of it you are a stranger to everyone on a new phone.', style: grey),
            Wrap(
              spacing: 8,
              children: [
                TextButton(onPressed: _backup, child: const Text('Make a backup')),
                TextButton(onPressed: _restore, child: const Text('Use a backup')),
              ],
            ),
          ],
        ),
      ),
    );
  }
}

/// Makes a backup of the ID (gives its text), or takes one back (gives the new code).
class _IdDialog extends StatefulWidget {
  const _IdDialog({required this.call, required this.restore});

  final SwapCall call;
  final bool restore;

  @override
  State<_IdDialog> createState() => _IdDialogState();
}

class _IdDialogState extends State<_IdDialog> {
  final _text = TextEditingController();
  final _password = TextEditingController();
  final _again = TextEditingController();
  String? _error;
  bool _busy = false;

  @override
  void dispose() {
    _text.dispose();
    _password.dispose();
    _again.dispose();
    super.dispose();
  }

  Future<void> _go() async {
    if (!widget.restore && _password.text != _again.text) {
      setState(() => _error = 'The two passwords are not the same.');
      return;
    }
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      final r = widget.restore
          ? await widget.call('people.id_restore', {'backup': _text.text, 'password': _password.text}) as String
          : (await widget.call('people.id_backup', {'password': _password.text}) as Map<String, dynamic>)['backup'] as String;
      if (mounted) Navigator.pop(context, r);
    } on SwapError catch (e) {
      if (mounted) {
        setState(() {
          _busy = false;
          _error = e.message;
        });
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final sc = Theme.of(context).colorScheme;
    Widget password(TextEditingController c, String label) =>
        TextField(controller: c, obscureText: true, autocorrect: false, enableSuggestions: false, decoration: InputDecoration(labelText: label));
    return AlertDialog(
      title: Text(widget.restore ? 'Use a backup' : 'Back up your ID'),
      scrollable: true,
      content: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          if (widget.restore) ...[
            const Text('Never use one ID on two phones or computers at the same time: other people would reach only one of them.'),
            TextField(controller: _text, minLines: 2, maxLines: 4, autocorrect: false, enableSuggestions: false, decoration: const InputDecoration(labelText: 'The backup text')),
            password(_password, "The backup's password"),
          ] else ...[
            const Text('Choose a password for the backup, of at least 8 characters.'),
            password(_password, 'Password'),
            password(_again, 'The same again'),
          ],
          if (_error != null) Padding(padding: const EdgeInsets.only(top: 8), child: Text(_error!, style: TextStyle(color: sc.error))),
        ],
      ),
      actions: [
        TextButton(onPressed: _busy ? null : () => Navigator.pop(context), child: const Text('Cancel')),
        FilledButton(onPressed: _busy ? null : _go, child: Text(_busy ? 'Working…' : widget.restore ? 'Use it' : 'Make it')),
      ],
    );
  }
}
