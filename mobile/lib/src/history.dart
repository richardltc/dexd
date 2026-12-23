import 'gateway_client.dart';

/// What the phone read from one chain: its transactions, and whether the reading started early enough for every
/// amount to be right.
typedef OwnHistory = ({List<GatewayTxHistoryItem> rows, bool whole});

/// Puts the list of transactions together, one line for each.
///
/// The gateway sends a line for each of the wallet's addresses a transaction touches (a payment with change is two:
/// what left one address and what came back to another), so its lines are added up. The phone's own reading then wins.
/// Where that reading started on a guess, an amount may be short of a coin spent from before it, so the gateway's
/// figure is kept for a transaction both have. [waiting] (sends and arrivals not yet in a block) only fills gaps.
List<GatewayTxHistoryItem> mergeHistory(
  List<GatewayTxHistoryItem> gateway,
  Map<String, OwnHistory> own,
  Iterable<GatewayTxHistoryItem> waiting,
) {
  String key(GatewayTxHistoryItem t) => '${t.coin}:${t.txid}';
  final merged = <String, GatewayTxHistoryItem>{};
  for (final t in gateway) {
    final before = merged[key(t)];
    merged[key(t)] = before == null
        ? t
        : GatewayTxHistoryItem(
            coin: t.coin,
            txid: t.txid,
            height: t.height,
            confirmations: t.confirmations,
            deltaUnits: before.deltaUnits + t.deltaUnits,
            timestamp: t.timestamp,
          );
  }
  for (final reading in own.values) {
    for (final t in reading.rows) {
      if (reading.whole || !merged.containsKey(key(t))) merged[key(t)] = t;
    }
  }
  for (final t in waiting) {
    merged.putIfAbsent(key(t), () => t);
  }
  return merged.values.toList();
}
