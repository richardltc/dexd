/// What the screens show. Amounts are always whole numbers of the smallest unit.
library;

/// The newest block of a coin that the phone has checked.
class ChainTip {
  const ChainTip({required this.height, required this.time});

  final int height;
  final int time;
}

/// A payment to or from the wallet.
class WalletTx {
  const WalletTx({
    required this.coin,
    required this.txid,
    required this.height,
    required this.confirmations,
    required this.deltaUnits,
    required this.timestamp,
  });

  final String coin;
  final String txid;
  final int height;
  final int confirmations;
  final BigInt deltaUnits;
  final int timestamp;
}

/// Someone's live signed offer, as `give → get`.
class MarketOrder {
  const MarketOrder({
    required this.orderId,
    required this.pair,
    required this.giveCoin,
    required this.giveUnits,
    required this.getCoin,
    required this.getUnits,
    required this.expiresAt,
  });

  final String orderId;
  final String pair;
  final String giveCoin;
  final BigInt giveUnits;
  final String getCoin;
  final BigInt getUnits;
  final int expiresAt;
}

/// Formats integer smallest-unit amounts as a plain decimal string (never uses `double`).
String formatUnits(BigInt units, {int decimals = 8}) {
  final isNeg = units.isNegative;
  final abs = units.abs();
  final divisor = BigInt.from(10).pow(decimals);
  final whole = abs ~/ divisor;
  final frac = abs % divisor;
  if (frac == BigInt.zero) {
    return '${isNeg ? '-' : ''}$whole';
  }
  final fracStr = frac.toString().padLeft(decimals, '0').replaceAll(RegExp(r'0+$'), '');
  return '${isNeg ? '-' : ''}$whole.$fracStr';
}
