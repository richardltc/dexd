/// The swap screens. The swaps themselves are run by dexd's own engine inside the app's Rust core, asked by the same
/// method names as dexd's RPC (`crates/dex-mobile/src/swaps.rs`). These widgets only show what it reports.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';

import 'people.dart';
import 'rust_bridge.dart';

/// A build for trying things with coins that are worth nothing. With real coins the core keeps swaps small for now.
const testCoins = appNetwork != 'mainnet';

/// Two dexds must hold the phone's refund before its coins leave (`WANTED` in dexd's watcher).
const watchersWanted = 2;

typedef SwapCall = Future<dynamic> Function(String method, Map<String, dynamic> params);

/// Only in a build for test coins: asks the playground to pay `address`.
Future<void> getTestCoins(String coin, String address) async {
  final [host, port] = ((jsonDecode(appTestNet) as Map<String, dynamic>)['faucet'] as String).split(':');
  final socket = await Socket.connect(host, int.parse(port), timeout: const Duration(seconds: 8));
  try {
    socket.write('pay $coin $address\n');
    await socket.flush();
  } finally {
    await socket.close();
    socket.destroy();
  }
}

/// What went wrong, in dexd's own words: what happened, and what to do about it.
class SwapError implements Exception {
  const SwapError(this.message, [this.hint = '']);

  final String message;
  final String hint;

  @override
  String toString() => hint.isEmpty ? message : '$message\n$hint';
}

/// Asks the core. Throws [SwapError].
Future<dynamic> callSwaps(String method, [Map<String, dynamic> params = const {}]) async {
  final reply = await swapsInBackground(jsonEncode({'method': method, 'params': params}));
  if (reply == null) throw const SwapError('The app could not reach its own swap engine.', 'Close the app and open it again.');
  final error = reply['error'];
  if (error is Map) throw SwapError('${error['message'] ?? 'Something went wrong.'}', '${error['hint'] ?? ''}');
  return reply['result'];
}

class SwapStep {
  const SwapStep(this.text, this.state, this.confirmations, this.required);

  final String text;

  /// `done`, `current` or `todo`.
  final String state;
  final int? confirmations;
  final int? required;
}

/// One swap as the core reports it (`SwapInfo` in docs/rpc.md), from this phone's side.
class Swap {
  Swap.fromJson(Map<String, dynamic> j)
      : id = j['swap_id'] as String,
        state = j['state'] as String,
        status = j['status'] as String,
        progress = (j['progress_percent'] as num).toInt(),
        deadline = (j['deadline'] as num?)?.toInt(),
        finished = j['finished'] as bool,
        person = Person.maybe(j['person']),
        watchers = (j['watchers'] as num?)?.toInt(),
        sendCoin = j[j['locks_first'] == true ? 'coin_a' : 'coin_b'] as String,
        getCoin = j[j['locks_first'] == true ? 'coin_b' : 'coin_a'] as String,
        sendUnits = BigInt.from(j[j['locks_first'] == true ? 'amount_a_units' : 'amount_b_units'] as int),
        getUnits = BigInt.from(j[j['locks_first'] == true ? 'amount_b_units' : 'amount_a_units'] as int),
        steps = [
          for (final s in (j['steps'] as List).cast<Map<String, dynamic>>())
            SwapStep(s['text'] as String, s['state'] as String, (s['confirmations'] as num?)?.toInt(), (s['required'] as num?)?.toInt()),
        ];

  final String id;
  final String state;
  final String status;
  final int progress;
  final int? deadline;
  final bool finished;
  final int? watchers;

  /// The other side.
  final Person? person;
  final String sendCoin;
  final String getCoin;
  final BigInt sendUnits;
  final BigInt getUnits;
  final List<SwapStep> steps;

  /// Nothing to do but wait for the time at which the coins can be taken back.
  bool get waitsForRefund => state == 'waiting_to_refund_a';
  bool get canCancel => state == 'accepted';

  bool get _seekingWatchers => state == 'funding_a' && (watchers ?? 0) < watchersWanted;

  /// One line for the lists and the notification.
  String get headline => switch (state) {
        'accepted' => 'Agreeing the swap with the other side.',
        'funding_a' when _seekingWatchers => 'Making sure your refund is safe before anything is locked.',
        'waiting_to_refund_a' => 'The swap did not go through. Your $sendCoin comes back by itself.',
        'completed' => 'Done. You have your $getCoin.',
        'refunded' => 'The swap did not go through. Your $sendCoin is back.',
        'aborted' => 'Cancelled. Nothing was locked.',
        _ => status,
      };

  /// What it means for the person holding the phone.
  String? get note => switch (state) {
        'accepted' => null,
        'funding_a' when _seekingWatchers =>
          'Two other dexds must hold your signed refund first. It can only pay you. If they cannot be found, the swap is called off and your coins stay where they are.',
        'funding_a' || 'waiting_for_b' =>
          'Two other dexds hold your refund. If this phone is lost or switched off, your $sendCoin comes back. Leaving it on lets the swap finish.',
        'claiming_b' => 'Leave the phone on until this is confirmed, so that it can raise the fee if the network is busy.',
        'waiting_to_refund_a' || 'refunding_a' =>
          '${deadline == null ? '' : 'You can have it from ${_when(deadline!)}. '}You need not keep the app open: the dexds that hold your refund send it if the app does not.',
        _ => null,
      };
}

String _when(int seconds) {
  const months = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
  final t = DateTime.fromMillisecondsSinceEpoch(seconds * 1000);
  return '${t.day} ${months[t.month - 1]}, ${t.hour.toString().padLeft(2, '0')}:${t.minute.toString().padLeft(2, '0')}';
}

/// "about 40 minutes", "about 2 hours".
String roughly(int seconds) {
  final minutes = (seconds / 60).ceil();
  if (minutes < 90) return minutes <= 1 ? 'about a minute' : 'about $minutes minutes';
  return 'about ${(minutes / 60).round()} hours';
}

/// Prices the swap, shows it, and starts it if the person agrees. Returns the swaps started.
/// With [offer], from that one offer instead of the best ones.
Future<List<Swap>?> reviewSwap(BuildContext context, {required String give, required String get, String? offer, SwapCall call = callSwaps}) =>
    showModalBottomSheet<List<Swap>>(
      context: context,
      showDragHandle: true,
      isScrollControlled: true,
      // a swap being started must not be lost sight of by a tap beside the sheet
      isDismissible: false,
      enableDrag: false,
      builder: (_) => _ReviewSheet(give: give, get: get, offer: offer, call: call),
    );

class _ReviewSheet extends StatefulWidget {
  const _ReviewSheet({required this.give, required this.get, required this.offer, required this.call});

  final String give;
  final String get;
  final String? offer;
  final SwapCall call;

  @override
  State<_ReviewSheet> createState() => _ReviewSheetState();
}

class _ReviewSheetState extends State<_ReviewSheet> {
  Map<String, dynamic>? _quote;
  SwapError? _error;
  bool _starting = false;
  Timer? _tick;

  @override
  void initState() {
    super.initState();
    _ask();
    _tick = Timer.periodic(const Duration(seconds: 1), (_) => setState(() {}));
  }

  @override
  void dispose() {
    _tick?.cancel();
    super.dispose();
  }

  Future<void> _ask() async {
    setState(() {
      _quote = null;
      _error = null;
    });
    try {
      final q = await widget.call('swap.quote', {'give': widget.give, 'get': widget.get, 'order_id': ?widget.offer});
      if (mounted) setState(() => _quote = q as Map<String, dynamic>);
    } on SwapError catch (e) {
      if (mounted) setState(() => _error = e);
    }
  }

  Future<void> _start() async {
    setState(() => _starting = true);
    try {
      final r = await widget.call('swap.start', {'quote_id': _quote!['quote_id']}) as Map<String, dynamic>;
      if (!mounted) return;
      Navigator.pop(context, [for (final s in (r['swaps'] as List).cast<Map<String, dynamic>>()) Swap.fromJson(s)]);
    } on SwapError catch (e) {
      if (mounted) {
        setState(() {
          _starting = false;
          _error = e;
        });
      }
    }
  }

  int get _secondsLeft => ((_quote?['expires_at'] as num?)?.toInt() ?? 0) - DateTime.now().millisecondsSinceEpoch ~/ 1000;

  @override
  Widget build(BuildContext context) {
    final tt = Theme.of(context).textTheme;
    final sc = Theme.of(context).colorScheme;
    final grey = tt.bodyMedium?.copyWith(color: sc.onSurfaceVariant);
    final q = _quote;
    Widget row(String label, String value, {bool strong = false}) => Padding(
          padding: const EdgeInsets.symmetric(vertical: 5),
          child: Row(
            children: [
              Text(label, style: grey),
              const SizedBox(width: 12),
              Expanded(
                child: Text(value, textAlign: TextAlign.end, style: strong ? tt.titleMedium?.copyWith(fontWeight: FontWeight.w700) : tt.bodyMedium),
              ),
            ],
          ),
        );
    final old = q != null && !_starting && _secondsLeft <= 0;
    return SafeArea(
      child: SingleChildScrollView(
        padding: const EdgeInsets.fromLTRB(20, 4, 20, 20),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Text('Review swap', style: tt.titleLarge),
            const SizedBox(height: 12),
            if (_error != null)
              Text('$_error', style: TextStyle(color: sc.error))
            else if (q == null)
              const Padding(padding: EdgeInsets.all(24), child: Center(child: CircularProgressIndicator()))
            else ...[
              row('You send', '${q['give']}', strong: true),
              row('You get', '${q['get']}', strong: true),
              const Divider(height: 20),
              // the first is for sending, on top; the second is for collecting, out of what you get
              for (final (i, f) in (q['fees'] as List).cast<Map<String, dynamic>>().indexed)
                row(i == 0 ? 'Network fee on top' : 'Network fee out of what you get', '${f['text']}'),
              row('Arrives in your wallet', '${q['receive']}', strong: true),
              for (final p in {
                for (final f in (q['fills'] as List? ?? const []).cast<Map<String, dynamic>>())
                  if (Person.maybe(f['person']) case final p?) p.code: p,
              }.values)
                row('From', p.text),
              row('Usually takes', roughly((q['estimated_duration_secs'] as num).toInt())),
              for (final w in q['warnings'] as List)
                Padding(padding: const EdgeInsets.only(top: 6), child: Text('$w', style: tt.bodySmall?.copyWith(color: sc.error))),
              const SizedBox(height: 10),
              Text(
                'Your coins are locked first, and the other side can only take them by paying you. If the swap does not go through, your coins come back by themselves after about two and a half days.',
                style: tt.bodySmall?.copyWith(color: sc.onSurfaceVariant),
              ),
            ],
            const SizedBox(height: 16),
            if (_starting)
              const Column(
                children: [
                  LinearProgressIndicator(),
                  SizedBox(height: 10),
                  Text('Starting. This can take up to a minute.'),
                ],
              )
            else ...[
              if (_error != null || old)
                FilledButton(onPressed: _ask, style: _tall, child: const Text('Get a new price'))
              else
                FilledButton(onPressed: q == null ? null : _start, style: _tall, child: Text(q == null ? 'Start swap' : 'Start swap ($_secondsLeft s)')),
              const SizedBox(height: 6),
              TextButton(onPressed: () => Navigator.pop(context), child: const Text('Not now')),
            ],
          ],
        ),
      ),
    );
  }

  static final _tall = FilledButton.styleFrom(minimumSize: const Size.fromHeight(48));
}

/// One swap in a list. Opens its own screen.
class SwapCard extends StatelessWidget {
  const SwapCard({super.key, required this.swap, required this.swaps, required this.icon, required this.amount});

  final Swap swap;
  final ValueListenable<List<Swap>> swaps;
  final Widget Function(String coin) icon;
  final String Function(BigInt units) amount;

  @override
  Widget build(BuildContext context) => Card(
        margin: const EdgeInsets.only(bottom: 8),
        clipBehavior: Clip.antiAlias,
        child: ListTile(
          leading: icon(swap.getCoin),
          title: Text('${amount(swap.sendUnits)} ${swap.sendCoin} → ${amount(swap.getUnits)} ${swap.getCoin}', style: const TextStyle(fontWeight: FontWeight.w600)),
          subtitle: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(swap.headline),
              if (!swap.finished)
                Padding(padding: const EdgeInsets.only(top: 8), child: LinearProgressIndicator(value: swap.progress / 100, minHeight: 4)),
            ],
          ),
          trailing: const Icon(Icons.chevron_right_rounded),
          onTap: () => openSwap(context, swap.id, swaps, amount),
        ),
      );
}

void openSwap(BuildContext context, String id, ValueListenable<List<Swap>> swaps, String Function(BigInt) amount) => unawaited(
      Navigator.push(context, MaterialPageRoute<void>(builder: (_) => SwapScreen(id: id, swaps: swaps, amount: amount))),
    );

class SwapScreen extends StatelessWidget {
  const SwapScreen({super.key, required this.id, required this.swaps, required this.amount, this.call = callSwaps});

  final String id;
  final ValueListenable<List<Swap>> swaps;
  final String Function(BigInt units) amount;
  final SwapCall call;

  Future<void> _cancel(BuildContext context) async {
    final messenger = ScaffoldMessenger.of(context);
    try {
      await call('swaps.abort', {'swap_id': id});
      messenger.showSnackBar(const SnackBar(content: Text('Cancelled. Nothing was locked.')));
    } on SwapError catch (e) {
      messenger.showSnackBar(SnackBar(content: Text('$e')));
    }
  }

  @override
  Widget build(BuildContext context) {
    final tt = Theme.of(context).textTheme;
    final sc = Theme.of(context).colorScheme;
    return Scaffold(
      appBar: AppBar(title: const Text('Swap')),
      body: SafeArea(
        child: ValueListenableBuilder<List<Swap>>(
          valueListenable: swaps,
          builder: (context, list, _) {
            final s = list.where((s) => s.id == id).firstOrNull;
            if (s == null) return const Center(child: CircularProgressIndicator());
            return ListView(
              padding: const EdgeInsets.all(16),
              children: [
                Text('${amount(s.sendUnits)} ${s.sendCoin} → ${amount(s.getUnits)} ${s.getCoin}', style: tt.headlineSmall?.copyWith(fontWeight: FontWeight.w700)),
                const SizedBox(height: 6),
                Text(s.headline, style: tt.bodyLarge),
                if (s.person case final p?)
                  Row(
                    children: [
                      Flexible(child: Text('With ${p.text}', semanticsLabel: 'With ${p.spoken}', style: tt.bodyMedium?.copyWith(color: sc.onSurfaceVariant))),
                      if (p.name == null) TextButton(onPressed: () => askName(context, p.code, call: call), child: const Text('Save')),
                    ],
                  ),
                if (!s.finished) ...[const SizedBox(height: 12), LinearProgressIndicator(value: s.progress / 100, minHeight: 6)],
                const SizedBox(height: 16),
                if (s.steps.isNotEmpty)
                  Card(
                    child: Padding(
                      padding: const EdgeInsets.symmetric(vertical: 8),
                      child: Column(children: [for (final step in s.steps) _StepRow(step)]),
                    ),
                  ),
                if (s.note != null)
                  Padding(
                    padding: const EdgeInsets.only(top: 12),
                    child: Row(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Icon(Icons.shield_outlined, size: 20, color: sc.primary),
                        const SizedBox(width: 10),
                        Expanded(child: Text(s.note!, style: tt.bodyMedium?.copyWith(color: sc.onSurfaceVariant))),
                      ],
                    ),
                  ),
                if (s.canCancel)
                  Padding(padding: const EdgeInsets.only(top: 16), child: OutlinedButton(onPressed: () => _cancel(context), child: const Text('Cancel swap'))),
                const SizedBox(height: 20),
                SelectableText('Swap id: ${s.id}', style: tt.bodySmall?.copyWith(color: sc.onSurfaceVariant)),
              ],
            );
          },
        ),
      ),
    );
  }
}

class _StepRow extends StatelessWidget {
  const _StepRow(this.step);

  final SwapStep step;

  @override
  Widget build(BuildContext context) {
    final sc = Theme.of(context).colorScheme;
    final current = step.state == 'current';
    final counting = current && step.required != null && step.confirmations != null;
    return ListTile(
      dense: true,
      leading: SizedBox.square(
        dimension: 22,
        child: switch (step.state) {
          'done' => Icon(Icons.check_circle_rounded, color: Colors.green.shade600, size: 22),
          'current' => const Padding(padding: EdgeInsets.all(2), child: CircularProgressIndicator(strokeWidth: 2.5)),
          _ => Icon(Icons.circle_outlined, color: sc.outlineVariant, size: 22),
        },
      ),
      title: Text(step.text, style: TextStyle(fontSize: 15, fontWeight: current ? FontWeight.w600 : FontWeight.w400, color: step.state == 'todo' ? sc.onSurfaceVariant : null)),
      trailing: counting ? Text('${step.confirmations!.clamp(0, step.required!)} of ${step.required}', style: TextStyle(color: sc.onSurfaceVariant)) : null,
    );
  }
}
