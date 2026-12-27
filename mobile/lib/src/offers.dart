/// Offers made on this phone: reviewing one before it goes up, and the list of them. The phone's own dexd does the sums.
library;

import 'package:flutter/material.dart';

import 'models.dart';
import 'rate.dart';
import 'swaps.dart';

/// One offer of ours, as the core reports it (`OrderInfo` in docs/rpc.md), from the side of the person who made it.
class MyOffer {
  const MyOffer({required this.id, required this.send, required this.sendUnits, required this.get, required this.getUnits, required this.live});

  factory MyOffer.fromJson(Map<String, dynamic> j) {
    final [base, quote] = (j['pair'] as String).split('-');
    final sell = j['side'] == 'sell';
    final amount = BigInt.from(j['base_amount_units'] as int);
    // what is asked is rounded up and what is given is rounded down, as a swap would
    final scaled = amount * (parseAmount(j['price'] as String) ?? BigInt.zero);
    final one = BigInt.from(100000000);
    final other = sell ? (scaled + one - BigInt.one) ~/ one : scaled ~/ one;
    return MyOffer(
      id: j['order_id'] as String,
      send: sell ? base : quote,
      sendUnits: sell ? amount : other,
      get: sell ? quote : base,
      getUnits: sell ? other : amount,
      live: j['live'] as bool,
    );
  }

  final String id;
  final String send;

  /// What is left of it, if some was taken.
  final BigInt sendUnits;
  final String get;
  final BigInt getUnits;

  /// Other people can take it right now.
  final bool live;
}

/// Shows what an offer would be, and puts it up when that is confirmed. Says whether it is up.
Future<bool> reviewOffer(BuildContext context, {required String give, required String get, required bool parts, String? arrives, SwapCall call = callSwaps}) async =>
    await showModalBottomSheet<bool>(
      context: context,
      showDragHandle: true,
      isScrollControlled: true,
      builder: (_) => _OfferSheet(give: give, get: get, parts: parts, arrives: arrives, call: call),
    ) ??
    false;

class _OfferSheet extends StatefulWidget {
  const _OfferSheet({required this.give, required this.get, required this.parts, required this.arrives, required this.call});

  final String give;
  final String get;
  final bool parts;

  /// What reaches the wallet once the network fee is taken out, if that is known.
  final String? arrives;
  final SwapCall call;

  @override
  State<_OfferSheet> createState() => _OfferSheetState();
}

class _OfferSheetState extends State<_OfferSheet> {
  Map<String, dynamic>? _plan;
  SwapError? _error;
  bool _publishing = false;

  Map<String, Object?> get _asked => {'give': widget.give, 'get': widget.get, 'parts': widget.parts};

  @override
  void initState() {
    super.initState();
    _ask();
  }

  Future<void> _ask() async {
    try {
      final p = await widget.call('offers.plan', _asked) as Map<String, dynamic>;
      if (mounted) setState(() => _plan = p);
    } on SwapError catch (e) {
      if (mounted) setState(() => _error = e);
    }
  }

  Future<void> _publish() async {
    setState(() {
      _publishing = true;
      _error = null;
    });
    try {
      await widget.call('offers.make', _asked);
      if (mounted) Navigator.pop(context, true);
    } on SwapError catch (e) {
      if (mounted) {
        setState(() {
          _publishing = false;
          _error = e;
        });
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final tt = Theme.of(context).textTheme;
    final sc = Theme.of(context).colorScheme;
    final grey = tt.bodyMedium?.copyWith(color: sc.onSurfaceVariant);
    final p = _plan;
    final (send, get) = (widget.give.split(' ').last, widget.get.split(' ').last);
    Widget row(String label, String value) => Padding(
          padding: const EdgeInsets.symmetric(vertical: 5),
          child: Row(
            children: [
              Text(label, style: grey),
              const SizedBox(width: 12),
              Expanded(child: Text(value, textAlign: TextAlign.end, style: tt.titleMedium?.copyWith(fontWeight: FontWeight.w700))),
            ],
          ),
        );
    Widget says(IconData icon, String text) => Padding(
          padding: const EdgeInsets.only(top: 10),
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [Icon(icon, size: 18, color: sc.onSurfaceVariant), const SizedBox(width: 10), Expanded(child: Text(text, style: grey))],
          ),
        );
    return SafeArea(
      child: SingleChildScrollView(
        padding: const EdgeInsets.fromLTRB(20, 4, 20, 20),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Text('Review offer', style: tt.titleLarge),
            const SizedBox(height: 10),
            row('You send', widget.give),
            row('You get', widget.get),
            if (widget.arrives != null) row('Arrives in your wallet', widget.arrives!),
            const Divider(height: 20),
            if (p != null)
              says(
                Icons.call_split,
                p['can_split'] == true
                    ? 'Someone can take as little as ${p['least_give']} $send for ${p['least_get']} $get. What is left stays on offer. You pay network fees for each part taken.'
                    : 'Someone has to take all of it in one swap.',
              ),
            says(Icons.smartphone, 'It stays up until you cancel it, while this phone is on, online and your wallet is unlocked. This uses some battery.'),
            says(Icons.shield_outlined, 'When someone takes it, the swap starts by itself. Your $send is locked only once two other dexds hold your refund, so it comes back if anything stops.'),
            if (_error != null) ...[
              const SizedBox(height: 14),
              Text('$_error', style: tt.bodyMedium?.copyWith(color: sc.error)),
            ],
            const SizedBox(height: 18),
            FilledButton(
              onPressed: p == null || _publishing ? null : _publish,
              style: FilledButton.styleFrom(minimumSize: const Size.fromHeight(48)),
              child: Text(_publishing ? 'Publishing…' : 'Publish offer'),
            ),
            TextButton(onPressed: _publishing ? null : () => Navigator.pop(context, false), child: const Text('Not now')),
          ],
        ),
      ),
    );
  }
}

/// "Your offers" on Home.
class MyOffersCard extends StatelessWidget {
  const MyOffersCard({super.key, required this.offers, required this.locked, required this.balances, required this.icon, required this.onCancel});

  final List<MyOffer> offers;
  final bool locked;

  /// What can be spent of each coin; only the coins that have been read to the end.
  final Map<String, BigInt> balances;
  final Widget Function(String coin, double size) icon;
  final void Function(MyOffer) onCancel;

  /// Why an offer is not up. The core keeps up as many as the coins cover (`Node::covered`).
  String _hidden(String coin) {
    if (locked) return 'Hidden until you unlock your wallet';
    final have = balances[coin];
    final need = offers.where((o) => o.send == coin).fold(BigInt.zero, (sum, o) => sum + o.sendUnits);
    if (have == null || have >= need) return 'Hidden for now. It comes back by itself.';
    return 'Hidden: your offers need ${formatUnits(need)} $coin and you have ${formatUnits(have)}. Add $coin or cancel an offer.';
  }

  @override
  Widget build(BuildContext context) {
    final tt = Theme.of(context).textTheme;
    final sc = Theme.of(context).colorScheme;
    final grey = tt.bodySmall?.copyWith(color: sc.onSurfaceVariant);
    return Card(
      margin: EdgeInsets.zero,
      child: Column(
        children: [
          for (final (i, o) in offers.indexed) ...[
            if (i > 0) const Divider(height: 1, indent: 16, endIndent: 16),
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 10, 8, 10),
              child: Row(
                children: [
                  icon(o.send, 24),
                  const Icon(Icons.arrow_right_alt, size: 20),
                  icon(o.get, 24),
                  const SizedBox(width: 12),
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text('Send ${formatUnits(o.sendUnits)} ${o.send}, get ${formatUnits(o.getUnits)} ${o.get}', style: tt.bodyMedium?.copyWith(fontWeight: FontWeight.w700)),
                        Text(rateWords(o.getUnits, o.sendUnits, o.send, o.get), style: grey),
                        Text(
                          o.live ? 'Other people can take it now' : _hidden(o.send),
                          style: grey?.copyWith(color: o.live ? null : sc.error),
                        ),
                      ],
                    ),
                  ),
                  TextButton(
                    onPressed: () => onCancel(o),
                    child: Text('Cancel', semanticsLabel: 'Cancel the offer of ${formatUnits(o.sendUnits)} ${o.send}'),
                  ),
                ],
              ),
            ),
          ],
        ],
      ),
    );
  }
}
