import 'models.dart';
import 'rate.dart';

/// The wallet as the phone's own dexd reports it (`app.state`), ready for the screens. The app keeps no list of coins of
/// its own.
class WalletView {
  WalletView({
    required this.unlocked,
    required this.tips,
    required this.busy,
    required this.balances,
    required this.free,
    required this.claimFees,
    required this.least,
    required this.returning,
    required this.notes,
    required this.history,
  });

  final bool unlocked;

  /// Per coin, the newest block the phone has checked. Left out until it has one.
  final Map<String, ChainTip> tips;

  /// Coins still being followed up to the present, or read for this wallet.
  final Set<String> busy;

  /// What can be spent. A coin is left out while the wallet is being read: half a balance would look like a loss.
  final Map<String, BigInt> balances;

  /// The most of each coin a swap or an offer can send: what can be spent, less what your offers promise and the network
  /// fee of locking it. Left out when `balances` leaves the coin out.
  final Map<String, BigInt> free;

  /// About what the network takes when a swap's coins are collected. It comes out of what you get.
  final Map<String, BigInt> claimFees;

  /// The least of each coin that a swap may be for, because of network fees.
  final Map<String, BigInt> least;

  /// Change of payments not yet in a block.
  final Map<String, BigInt> returning;
  final Map<String, String> notes;

  /// Newest first, with payments not yet in a block at the top.
  final List<WalletTx> history;

  factory WalletView.fromState(Map<String, dynamic> state) {
    final tips = <String, ChainTip>{};
    final busy = <String>{};
    final balances = <String, BigInt>{};
    final free = <String, BigInt>{};
    final claimFees = <String, BigInt>{};
    final least = <String, BigInt>{};
    final returning = <String, BigInt>{};
    final notes = <String, String>{};
    for (final c in (state['coins'] as List).cast<Map<String, dynamic>>()) {
      final coin = c['coin'] as String;
      final time = (c['time'] as num).toInt();
      if (c['claim_fee_units'] case final int fee) claimFees[coin] = BigInt.from(fee);
      if (c['least_units'] case final int units) least[coin] = BigInt.from(units);
      if (time > 0) tips[coin] = ChainTip(height: (c['height'] as num).toInt(), time: time);
      final reading = c['reading_percent'] as num?;
      if (c['state'] != 'synced' || reading != null) busy.add(coin);
      notes[coin] = [
        if (reading != null) 'Reading the $coin chain for your coins: ${reading.toInt()}%.',
        if (c['peers_disagree'] == true) 'Peers disagree about the $coin chain, so a balance shown now may change.',
      ].join(' ');
    }
    for (final b in (state['balances'] as List).cast<Map<String, dynamic>>()) {
      final coin = b['coin'] as String;
      if (b['scanning'] == true) continue;
      BigInt units(String key) => BigInt.from(b[key] as int);
      balances[coin] = units('confirmed_units');
      returning[coin] = units('unconfirmed_units');
      notes[coin] = [
        notes[coin] ?? '',
        if (units('immature_units') > BigInt.zero) '${formatUnits(units('immature_units'))} $coin was mined or staked too recently to spend.',
        if (b['history_complete'] == false)
          'Only $coin received in about the last three months is counted, because the date this wallet was first used is not known. '
              'Use "Look for older coins" to count the rest.',
      ].where((t) => t.isNotEmpty).join(' ');
    }
    for (final c in (state['coins'] as List).cast<Map<String, dynamic>>()) {
      final units = c['offerable_units'] as int?;
      if (units != null && balances.containsKey(c['coin'])) free[c['coin'] as String] = BigInt.from(units);
    }
    final history = [
      for (final t in (state['transactions'] as List).cast<Map<String, dynamic>>())
        WalletTx(
          coin: t['coin'] as String,
          txid: t['txid'] as String,
          height: (t['height'] as num?)?.toInt() ?? 0,
          confirmations: (t['confirmations'] as num).toInt(),
          deltaUnits: signedAmount(t['net'] as String),
          timestamp: (t['time'] as num).toInt(),
        ),
    ];
    return WalletView(
      unlocked: state['unlocked'] == true,
      tips: tips,
      busy: busy,
      balances: balances,
      free: free,
      claimFees: claimFees,
      least: least,
      returning: returning,
      notes: notes,
      history: sorted(history),
    );
  }
}

/// "-1.5" in the smallest unit.
BigInt signedAmount(String text) {
  final units = parseAmount(text.replaceFirst('-', '')) ?? BigInt.zero;
  return text.startsWith('-') ? -units : units;
}

/// The wallet's transactions with those only just heard of, one line for each.
List<WalletTx> withIncoming(List<WalletTx> history, Iterable<WalletTx> incoming) {
  final listed = {for (final t in history) '${t.coin}:${t.txid}'};
  return sorted([...incoming.where((t) => !listed.contains('${t.coin}:${t.txid}')), ...history]);
}

List<WalletTx> sorted(List<WalletTx> rows) => rows
  ..sort((a, b) {
    if ((a.confirmations == 0) != (b.confirmations == 0)) return a.confirmations == 0 ? -1 : 1;
    final byTime = b.timestamp.compareTo(a.timestamp);
    return byTime != 0 ? byTime : b.height.compareTo(a.height);
  });

/// A payment worked out but not sent, or sent.
class Payment {
  Payment.fromJson(Map<String, dynamic> json)
      : txid = json['txid'] as String,
        amountUnits = BigInt.from(json['amount_units'] as int),
        feeUnits = BigInt.from(json['fee_units'] as int),
        changeUnits = BigInt.from(json['change_units'] as int),
        peers = (json['broadcast_peers'] as num).toInt();

  final String txid;
  final BigInt amountUnits;
  final BigInt feeUnits;
  final BigInt changeUnits;

  /// How many of the coin's nodes took it. 0: it is saved, and sent when one can be reached.
  final int peers;
}
