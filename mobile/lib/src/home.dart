/// The first screen: what is running, what you have and what you can do now. The same parts, order and words as the
/// desktop's Home page (`viewHome` in crates/dex-rpc/ui/app.js).
library;

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';

import 'models.dart';
import 'offers.dart';
import 'rate.dart';
import 'swaps.dart';

/// "Good morning. All quiet."
String greeting(int hour, int running) {
  final hello = hour < 5
      ? 'Hello'
      : hour < 12
          ? 'Good morning'
          : hour < 18
              ? 'Good afternoon'
              : 'Good evening';
  return switch (running) {
    0 => '$hello. All quiet.',
    1 => '$hello. One swap is running.',
    _ => '$hello. $running swaps are running.',
  };
}

class HomeTab extends StatelessWidget {
  const HomeTab({
    super.key,
    required this.coins,
    required this.walletExists,
    required this.locked,
    required this.backupConfirmed,
    required this.balances,
    required this.pending,
    required this.lastBalances,
    required this.notes,
    required this.busy,
    required this.offers,
    required this.looking,
    required this.peers,
    required this.problem,
    required this.swaps,
    required this.mine,
    required this.onCancel,
    required this.network,
    required this.icon,
    required this.asOf,
    required this.onSwap,
    required this.swapsRead,
    required this.onSetRate,
    required this.onReceive,
    required this.onWallet,
  });

  /// Ticker and name of each coin.
  final List<(String, String)> coins;
  final bool walletExists;
  final bool locked;
  final bool backupConfirmed;
  final Map<String, BigInt> balances;
  final Map<String, BigInt> pending;
  final Map<String, (BigInt, int)> lastBalances;
  final Map<String, String> notes;
  final Set<String> busy;
  final List<MarketOrder> offers;
  final bool looking;
  final int peers;
  final String? problem;
  final ValueListenable<List<Swap>> swaps;
  final List<MyOffer> mine;
  final void Function(MyOffer) onCancel;

  /// Shown when the line about the network is opened.
  final Widget network;
  final Widget Function(String coin, double size) icon;
  final String Function(int seconds) asOf;

  /// Opens the Swap tab with these coins chosen.
  final void Function(String send, String get) onSwap;
  /// Whether `swaps` has been read yet: until then it says nothing about someone's first swap.
  final bool swapsRead;

  /// Opens the Swap tab to set a rate of one's own, with these coins chosen if they are named.
  final void Function(String? send, {String? get}) onSetRate;
  final void Function(String coin) onReceive;
  final VoidCallback onWallet;

  /// What is known of a coin: as it is now (a locked wallet is kept up to date too), or as last seen until that is read.
  BigInt? _held(String coin) {
    final now = balances[coin];
    return now != null && !busy.contains(coin) ? now : lastBalances[coin]?.$1 ?? now;
  }

  bool _has(String coin) => walletExists && (_held(coin) ?? BigInt.zero) > BigInt.zero;

  @override
  Widget build(BuildContext context) {
    final tt = Theme.of(context).textTheme;
    final grey = tt.bodySmall?.copyWith(color: Theme.of(context).colorScheme.onSurfaceVariant);
    return ValueListenableBuilder<List<Swap>>(
      valueListenable: swaps,
      builder: (context, list, _) {
        final running = [for (final s in list) if (!s.finished) s];
        final done = [for (final s in list) if (s.finished) s];
        return ListView(
          padding: const EdgeInsets.fromLTRB(16, 16, 16, 24),
          children: [
            Text(greeting(DateTime.now().hour, running.length), style: tt.headlineSmall?.copyWith(fontWeight: FontWeight.w700)),
            const SizedBox(height: 4),
            Text(
              running.isNotEmpty
                  ? 'Leave the phone on until it finishes. If anything stops, your coins come back to you.'
                  : 'Swap coins directly with other people. Your coins stay in your wallet until you do.',
              style: tt.bodyMedium?.copyWith(color: Theme.of(context).colorScheme.onSurfaceVariant),
            ),
            if (running.isNotEmpty) ...[
              _title(tt, running.length == 1 ? 'Swap in progress' : 'Swaps in progress'),
              for (final s in running) _swapCard(s),
            ],
            if (!walletExists || locked || !backupConfirmed) _walletCard(tt),
            if (!walletExists || (swapsRead && !list.any((s) => s.state == 'completed'))) _firstSwap(tt, grey, running.isNotEmpty),
            _title(tt, 'Your coins'),
            _coins(context, tt, grey),
            _title(tt, 'Available now'),
            _CoinPick(
              coins: [for (final c in coins) c.$1],
              options: swapOptions(offers, ''),
              icon: icon,
              builder: (coin, options) => Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  _available(tt, grey, options, coin),
                  Align(
                    alignment: Alignment.centerLeft,
                    child: TextButton(onPressed: () => onSetRate(null, get: coin), child: const Text('Not the swap you want? Set my rate')),
                  ),
                ],
              ),
            ),
            if (mine.isNotEmpty) ...[
              _title(tt, 'Your offers'),
              MyOffersCard(offers: mine, locked: locked, balances: {for (final b in balances.entries) if (!busy.contains(b.key)) b.key: b.value}, icon: icon, onCancel: onCancel),
            ],
            if (done.isNotEmpty) ...[
              _title(tt, 'Finished swaps'),
              for (final s in done.take(3)) _swapCard(s),
              if (done.length > 3)
                Align(
                  alignment: Alignment.centerLeft,
                  child: TextButton(
                    onPressed: () => Navigator.push(context, MaterialPageRoute<void>(builder: (_) => _AllSwaps(swaps: swaps, card: _swapCard))),
                    child: Text('All ${done.length} finished swaps'),
                  ),
                ),
            ],
            const SizedBox(height: 16),
            _network(tt, grey),
          ],
        );
      },
    );
  }

  Widget _title(TextTheme tt, String text) => Padding(
        padding: const EdgeInsets.only(top: 20, bottom: 8),
        child: Semantics(header: true, child: Text(text, style: tt.titleMedium?.copyWith(fontWeight: FontWeight.w700))),
      );

  Widget _swapCard(Swap s) => SwapCard(key: ValueKey(s.id), swap: s, swaps: swaps, icon: (c) => icon(c, 28), amount: formatUnits);

  /// The one thing to do first, if there is one.
  Widget _walletCard(TextTheme tt) {
    final (title, text, button) = !walletExists
        ? ('Start with a wallet', 'It is made on this phone, and only you have its keys.', 'Create or restore a wallet')
        : locked
            ? ('Your wallet is locked', 'Unlock it to swap, send or receive.', 'Unlock')
            : ('Confirm your recovery words', 'Without them, a lost phone means lost coins.', 'Check my recovery words');
    return Card(
      margin: const EdgeInsets.only(top: 16),
      child: Padding(
        padding: const EdgeInsets.all(16),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Text(title, style: tt.titleSmall?.copyWith(fontWeight: FontWeight.w700)),
            const SizedBox(height: 2),
            Text(text, style: tt.bodyMedium),
            const SizedBox(height: 12),
            FilledButton(onPressed: onWallet, style: FilledButton.styleFrom(minimumSize: const Size.fromHeight(48)), child: Text(button)),
          ],
        ),
      ),
    );
  }

  /// Three steps for someone who has never swapped. Gone after the first finished swap.
  Widget _firstSwap(TextTheme tt, TextStyle? grey, bool swapping) {
    final steps = [
      ('Add coins', 'Press Receive next to a coin below and send some to the address it shows. Network fees come out of it too.', coins.any((c) => _has(c.$1))),
      ('Swap', 'Pick one under Available now, or use Set my rate and wait for someone to take it.', swapping),
      ('Leave the phone on', 'Until the swap finishes. If it cannot finish, your coins come back to you.', false),
    ];
    return Card(
      margin: const EdgeInsets.only(top: 16),
      child: Padding(
        padding: const EdgeInsets.all(16),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Semantics(header: true, child: Text('How to make your first swap', style: tt.titleSmall?.copyWith(fontWeight: FontWeight.w700))),
            for (final (i, (title, text, done)) in steps.indexed)
              Padding(
                padding: const EdgeInsets.only(top: 12),
                child: Row(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    SizedBox(
                      width: 28,
                      child: done
                          ? Icon(Icons.check_circle, size: 20, color: Colors.green.shade600, semanticLabel: 'Done')
                          : Text('${i + 1}.', style: tt.bodyMedium?.copyWith(fontWeight: FontWeight.w700)),
                    ),
                    Expanded(
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [Text(title, style: tt.bodyMedium?.copyWith(fontWeight: FontWeight.w700)), Text(text, style: grey)],
                      ),
                    ),
                  ],
                ),
              ),
          ],
        ),
      ),
    );
  }

  Widget _coins(BuildContext context, TextTheme tt, TextStyle? grey) {
    final options = swapOptions(offers, '');
    return Card(
      margin: EdgeInsets.zero,
      child: Column(
        children: [
          for (final (i, (ticker, name)) in coins.indexed) ...[
            if (i > 0) const Divider(height: 1, indent: 16, endIndent: 16),
            _coin(tt, grey, ticker, name, [for (final o in options) if (o.send == ticker) o.get]),
          ],
        ],
      ),
    );
  }

  Widget _coin(TextTheme tt, TextStyle? grey, String ticker, String name, List<String> into) {
    final held = walletExists ? _held(ticker) : BigInt.zero;
    final coming = pending[ticker] ?? BigInt.zero;
    final last = lastBalances[ticker];
    final note = !walletExists
        ? 'None yet'
        : busy.contains(ticker)
            ? notes[ticker] ?? 'Checking…'
            : !balances.containsKey(ticker) && (last != null || locked)
                ? (last == null ? 'Unlock to see it' : asOf(last.$2))
                : coming > BigInt.zero
                    ? '${formatUnits(coming)} $ticker on the way'
                    : held == null
                        ? 'Loading…'
                        : held == BigInt.zero
                            ? 'None yet. Receive some to swap it.'
                            : into.isEmpty
                                ? (looking ? 'Looking for offers…' : 'No one is offering a swap for it now')
                                : 'Can be swapped for ${into.join(' or ')} now';
    return Padding(
      padding: const EdgeInsets.fromLTRB(16, 12, 8, 6),
      child: Column(
        children: [
          Row(
            children: [
              icon(ticker, 32),
              const SizedBox(width: 12),
              Text(name, style: tt.titleSmall?.copyWith(fontWeight: FontWeight.w700)),
              const SizedBox(width: 8),
              Expanded(
                child: Padding(
                  padding: const EdgeInsets.only(right: 8),
                  child: Text(
                    held == null ? '–' : '${formatUnits(held)} $ticker',
                    textAlign: TextAlign.end,
                    style: tt.titleSmall?.copyWith(fontWeight: FontWeight.w700, fontFeatures: const [FontFeature.tabularFigures()]),
                  ),
                ),
              ),
            ],
          ),
          Padding(
            padding: const EdgeInsets.only(left: 44),
            child: _Beside(
              left: Text(note, style: grey),
              right: Wrap(
                alignment: WrapAlignment.end,
                children: [
                  if (_has(ticker) && into.isNotEmpty) TextButton(style: _slim, onPressed: () => onSwap(ticker, into.first), child: Text('Swap', semanticsLabel: 'Swap $ticker')),
                  if (_has(ticker) && into.isEmpty && !looking) TextButton(style: _slim, onPressed: () => onSetRate(ticker), child: Text('Set my rate', semanticsLabel: 'Set my rate for $ticker')),
                  TextButton(style: _slim, onPressed: () => onReceive(ticker), child: Text('Receive', semanticsLabel: 'Receive $ticker')),
                ],
              ),
            ),
          ),
        ],
      ),
    );
  }

  /// The swaps other people's offers make possible, from the side of the person holding the phone; with coins they have
  /// at the front. [coin]: the one they want to get, if they picked one.
  Widget _available(TextTheme tt, TextStyle? grey, List<SwapOption> all, String? coin) {
    final sorted = [...all.where((o) => _has(o.send)), ...all.where((o) => !_has(o.send))];
    return Card(
      margin: EdgeInsets.zero,
      child: sorted.isEmpty
          ? ListTile(
              title: Text(
                looking
                    ? (peers == 0 ? 'Looking for other people…' : 'Looking for offers…')
                    : 'Nobody else is offering ${coin ?? 'a swap'} right now.',
                style: tt.bodyMedium,
              ),
              subtitle: peers == 0 && problem != null ? Text(problem!) : null,
            )
          : Column(
              children: [
                for (final (i, o) in sorted.indexed) ...[
                  if (i > 0) const Divider(height: 1, indent: 16, endIndent: 16),
                  _option(tt, grey, o),
                ],
              ],
            ),
    );
  }

  Widget _option(TextTheme tt, TextStyle? grey, SwapOption o) => Padding(
        padding: const EdgeInsets.fromLTRB(16, 10, 12, 10),
        child: _Beside(
          left: Row(
            children: [
              icon(o.send, 24),
              const Icon(Icons.arrow_right_alt, size: 20),
              icon(o.get, 24),
              const SizedBox(width: 12),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text('Send ${o.send}, get ${o.get}', style: tt.bodyMedium?.copyWith(fontWeight: FontWeight.w700)),
                    Text('Up to ${formatUnits(o.units)} ${o.get}, from ${formatUnits(o.least)} ${o.send}', style: grey),
                    Text(o.count == 1 ? o.rate : 'Best rate: ${o.rate}', style: grey),
                  ],
                ),
              ),
            ],
          ),
          right: _has(o.send)
              ? FilledButton(onPressed: () => onSwap(o.send, o.get), child: Text('Swap', semanticsLabel: 'Swap ${o.send} for ${o.get}'))
              : OutlinedButton(onPressed: () => onReceive(o.send), child: Text('Get ${o.send}', semanticsLabel: 'Get ${o.send} first')),
        ),
      );

  Widget _network(TextTheme tt, TextStyle? grey) => Card(
        margin: EdgeInsets.zero,
        clipBehavior: Clip.antiAlias,
        child: ExpansionTile(
          shape: const Border(),
          leading: Icon(peers > 0 ? Icons.hub_outlined : Icons.wifi_off_rounded),
          title: Text(
            peers == 0
                ? 'Not connected to other people yet'
                : 'Connected to $peers other ${peers == 1 ? 'dexd' : 'dexds'}',
            style: tt.bodyMedium,
          ),
          children: [Padding(padding: const EdgeInsets.fromLTRB(12, 0, 12, 0), child: network)],
        ),
      );
}

/// Buttons that keep the full height for a finger, with less room at their sides.
final _slim = TextButton.styleFrom(padding: const EdgeInsets.symmetric(horizontal: 8), minimumSize: const Size(48, 48));

/// Text with buttons beside it, or below it when the phone is set to large text.
class _Beside extends StatelessWidget {
  const _Beside({required this.left, required this.right});

  final Widget left;
  final Widget right;

  @override
  Widget build(BuildContext context) => MediaQuery.textScalerOf(context).scale(10) > 12.5
      ? Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [left, Align(alignment: Alignment.centerRight, child: right)])
      : LayoutBuilder(
          builder: (_, box) => Row(
            children: [
              Expanded(child: left),
              const SizedBox(width: 8),
              // on a narrow phone the buttons go under each other instead of over the edge
              ConstrainedBox(constraints: BoxConstraints(maxWidth: box.maxWidth * 0.62), child: right),
            ],
          ),
        );
}

/// A button for each coin with how much of it other people are offering, and under them the swaps that get the one picked.
/// Nothing but the swaps when there are no offers at all.
class _CoinPick extends StatefulWidget {
  const _CoinPick({required this.coins, required this.options, required this.icon, required this.builder});

  final List<String> coins;
  final List<SwapOption> options;
  final Widget Function(String coin, double size) icon;
  final Widget Function(String? coin, List<SwapOption> options) builder;

  @override
  State<_CoinPick> createState() => _CoinPickState();
}

class _CoinPickState extends State<_CoinPick> {
  static const _kept = 'home-coin';
  String? _coin;

  @override
  void initState() {
    super.initState();
    // kept while the app runs: scrolling away or opening another tab takes this off the screen
    _coin = PageStorage.maybeOf(context)?.readState(context, identifier: _kept) as String?;
  }

  void _pick(String? coin) {
    setState(() => _coin = coin);
    PageStorage.maybeOf(context)?.writeState(context, coin, identifier: _kept);
  }

  @override
  Widget build(BuildContext context) {
    final all = widget.options;
    if (all.isEmpty) return widget.builder(null, all);
    final tt = Theme.of(context).textTheme;
    final grey = Theme.of(context).colorScheme.onSurfaceVariant;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Text('How much other people are offering. Pick the coin you want to get:', style: tt.bodySmall?.copyWith(color: grey)),
        const SizedBox(height: 4),
        Wrap(
          spacing: 8,
          runSpacing: 4,
          children: [
            ChoiceChip(label: const Text('All'), selected: _coin == null, showCheckmark: false, onSelected: (_) => _pick(null)),
            for (final c in widget.coins) _chip(c, onOffer(all, c), grey),
          ],
        ),
        const SizedBox(height: 8),
        widget.builder(_coin, _coin == null ? all : [for (final o in all) if (o.get == _coin) o]),
      ],
    );
  }

  Widget _chip(String coin, BigInt units, Color grey) {
    final none = units == BigInt.zero;
    final amount = none ? 'none' : roughUnits(units);
    return ChoiceChip(
      avatar: Opacity(opacity: none ? 0.5 : 1, child: widget.icon(coin, 18)),
      label: Text('$coin $amount', semanticsLabel: '$coin, $amount on offer', style: none ? TextStyle(color: grey) : null),
      selected: _coin == coin,
      showCheckmark: false,
      onSelected: (_) => _pick(coin),
    );
  }
}

class _AllSwaps extends StatelessWidget {
  const _AllSwaps({required this.swaps, required this.card});

  final ValueListenable<List<Swap>> swaps;
  final Widget Function(Swap) card;

  @override
  Widget build(BuildContext context) => Scaffold(
        appBar: AppBar(title: const Text('Finished swaps')),
        body: SafeArea(
          child: ValueListenableBuilder<List<Swap>>(
            valueListenable: swaps,
            builder: (context, list, _) {
              final done = [for (final s in list) if (s.finished) s];
              return ListView.builder(padding: const EdgeInsets.all(16), itemCount: done.length, itemBuilder: (_, i) => card(done[i]));
            },
          ),
        ),
      );
}
