/// A suggested amount for "Set my rate", worked out from other people's offers only (as dexd does: no outside price
/// site is asked). Whole-number arithmetic throughout; rates are kept as fractions.
library;

import 'gateway_client.dart';

/// How much of the coin wanted for one of the coin sent, as `num / den`.
class Rate {
  const Rate(this.num, this.den, this.basis);

  final BigInt num;
  final BigInt den;

  /// Where it comes from, in plain English.
  final String basis;

  BigInt amountFor(BigInt sendUnits) => sendUnits * num ~/ den;
}

/// Halfway between the best offer on each side, or the one side that has offers. `null` when nobody has offered.
Rate? suggestedRate(Iterable<MarketOrder> offers, String send, String get) {
  // as (num, den): what others ask when sending the same coin (the lowest), and what they give for it (the highest)
  (BigInt, BigInt)? asking;
  (BigInt, BigInt)? giving;
  for (final o in offers) {
    if (o.giveUnits <= BigInt.zero || o.getUnits <= BigInt.zero) continue;
    if (o.giveCoin == send && o.getCoin == get) {
      if (asking == null || o.getUnits * asking.$2 < asking.$1 * o.giveUnits) asking = (o.getUnits, o.giveUnits);
    } else if (o.giveCoin == get && o.getCoin == send) {
      if (giving == null || o.giveUnits * giving.$2 > giving.$1 * o.getUnits) giving = (o.giveUnits, o.getUnits);
    }
  }
  if (asking != null && giving != null) {
    return Rate(asking.$1 * giving.$2 + giving.$1 * asking.$2, BigInt.two * asking.$2 * giving.$2,
        'halfway between the best offers on each side');
  }
  if (asking != null) return Rate(asking.$1, asking.$2, 'the best offer from others swapping $send for $get');
  if (giving != null) return Rate(giving.$1, giving.$2, 'the best offer you could take now');
  return null;
}

/// Rounds a SUGGESTED amount so it reads easily: whole coins from 100, two decimals from 1, four figures below that.
BigInt tidyAmount(BigInt units) {
  final one = BigInt.from(100000000);
  final BigInt step;
  if (units >= one * BigInt.from(100)) {
    step = one;
  } else if (units >= one) {
    step = BigInt.from(1000000);
  } else {
    final digits = units.toString().length;
    step = BigInt.from(10).pow(digits > 4 ? digits - 4 : 0);
  }
  return (units + step ~/ BigInt.two) ~/ step * step;
}

/// An amount as typed, in the smallest unit; `null` unless it is a positive number with at most 8 decimals.
BigInt? parseAmount(String raw) {
  final cleaned = raw.trim();
  if (!RegExp(r'^\d+(\.\d{0,8})?$').hasMatch(cleaned)) return null;
  final parts = cleaned.split('.');
  final frac = parts.length > 1 ? parts[1].padRight(8, '0') : '00000000';
  final units = BigInt.parse(parts[0]) * BigInt.from(100000000) + BigInt.parse(frac);
  return units > BigInt.zero ? units : null;
}
