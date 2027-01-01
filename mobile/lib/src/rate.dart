/// A suggested amount for "Set my rate", worked out from other people's offers only (as dexd does: no outside price
/// site is asked). Whole-number arithmetic throughout; rates are kept as fractions.
library;

import 'models.dart';

/// How much of the coin wanted for one of the coin sent, as `num / den`.
class Rate {
  const Rate(this.num, this.den, this.basis);

  final BigInt num;
  final BigInt den;

  /// Where it comes from, in plain English.
  final String basis;

  BigInt amountFor(BigInt sendUnits) => sendUnits * num ~/ den;
}

/// Halfway between the best offer on each side, or the one side that has offers. Never less than someone already gives, so one
/// odd offer cannot drag it down. `null` when nobody has offered.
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
  if (asking != null && giving != null && asking.$1 * giving.$2 >= giving.$1 * asking.$2) {
    return Rate(asking.$1 * giving.$2 + giving.$1 * asking.$2, BigInt.two * asking.$2 * giving.$2,
        'halfway between the best offers on each side');
  }
  if (giving != null) return Rate(giving.$1, giving.$2, 'the best offer you could take now');
  if (asking != null) return Rate(asking.$1, asking.$2, 'the best offer from others swapping $send for $get');
  return null;
}

/// Someone's offers that make one swap possible now: send [send], get [get].
class SwapOption {
  const SwapOption(this.send, this.get, this.count, this.units, this.best, this.least);

  final String send;
  final String get;
  final int count;

  /// How much of [get] they offer together.
  final BigInt units;

  /// The offer that gives the most for what is sent.
  final MarketOrder best;

  /// The least of [send] that any of them takes.
  final BigInt least;

  String get rate => rateWords(best.giveUnits, best.getUnits, send, get);
}

/// Every swap that offers make possible, the ones sending [first] at the front.
List<SwapOption> swapOptions(Iterable<MarketOrder> offers, String first) {
  final found = <(String, String), SwapOption>{};
  for (final o in offers) {
    if (o.giveUnits <= BigInt.zero || o.getUnits <= BigInt.zero) continue;
    final key = (o.getCoin, o.giveCoin);
    final had = found[key];
    final better = had == null || o.giveUnits * had.best.getUnits > had.best.giveUnits * o.getUnits;
    found[key] = SwapOption(o.getCoin, o.giveCoin, (had?.count ?? 0) + 1, (had?.units ?? BigInt.zero) + o.giveUnits,
        better ? o : had.best, had == null || o.leastGetUnits < had.least ? o.leastGetUnits : had.least);
  }
  final all = found.values.toList();
  all.sort((a, b) {
    final front = (a.send == first ? 0 : 1) - (b.send == first ? 0 : 1);
    return front != 0 ? front : '${a.send}${a.get}'.compareTo('${b.send}${b.get}');
  });
  return all;
}

/// How much of [coin] those swaps give, all together.
BigInt onOffer(Iterable<SwapOption> options, String coin) => options.fold(BigInt.zero, (sum, o) => o.get == coin ? sum + o.units : sum);

/// For reading at a glance: an amount cut short, never rounded up, and never cut to nothing. The same as the desktop's.
String roughUnits(BigInt units) {
  final [whole, ...rest] = formatUnits(units).split('.');
  final frac = rest.isEmpty ? '' : rest.first;
  final keep = whole.length >= 4 ? 0 : whole != '0' ? 2 : 6;
  final cut = frac.substring(0, frac.length < keep ? frac.length : keep).replaceAll(RegExp(r'0+$'), '');
  if (cut.isNotEmpty) return '$whole.$cut';
  return whole == '0' && frac.isNotEmpty ? '0.$frac' : whole;
}

/// The offers that give [get] for [send], the best rate first.
List<MarketOrder> offersToTake(Iterable<MarketOrder> offers, String send, String get) => [
      for (final o in offers)
        if (o.giveCoin == get && o.getCoin == send && o.giveUnits > BigInt.zero && o.getUnits > BigInt.zero) o,
    ]..sort((a, b) => (b.giveUnits * a.getUnits).compareTo(a.giveUnits * b.getUnits));

/// "1 DIVI = 109.5 RDD" for getting [num] of [get] for [den] of [send], turned round so the figure is not below 1. Shown
/// to six figures.
String rateWords(BigInt num, BigInt den, String send, String get) {
  if (num <= BigInt.zero || den <= BigInt.zero) return '';
  final one = BigInt.from(100000000);
  final (a, b, value) = num >= den ? (send, get, num * one ~/ den) : (get, send, den * one ~/ num);
  final digits = value.toString().length;
  final step = BigInt.from(10).pow(digits > 6 ? digits - 6 : 0);
  return '1 $a = ${formatUnits((value + step ~/ BigInt.two) ~/ step * step)} $b';
}

/// Under "You get" in "Set my rate": what reaches the wallet, as the network fee for collecting the coins comes out of
/// it. `added`: the fee is in the amount already. Null when the fee is not known, or would take all of it.
String? arrivesNote(BigInt? get, BigInt? fee, String coin, {required bool added}) {
  if (get == null || fee == null || fee <= BigInt.zero || get <= fee) return null;
  final (net, cost) = ('${formatUnits(get - fee)} $coin', '${formatUnits(fee)} $coin');
  return added
      ? 'About $net arrives in your wallet, after the network fee of about $cost.'
      : 'The network fee, about $cost, comes out of this: about $net arrives in your wallet.';
}

/// Under "You get" in "Swap now": what reaches the wallet, the rate of a quote, and how much of what was typed it leaves
/// unused.
String quoteNote(BigInt typed, BigInt give, BigInt get, BigInt arrives, String send, String receive) {
  final rate = 'About ${formatUnits(arrives)} $receive arrives in your wallet, after the network fee. ${rateWords(get, give, send, receive)}.';
  if (give >= typed) return rate;
  return 'Uses ${formatUnits(give)} of your ${formatUnits(typed)} $send. $rate';
}

/// The least to send in an offer of [send] for [get] (any two amounts at its rate), so that both coins are over the least
/// a swap may be for. Null when that is not known, or there is none.
BigInt? leastToSend(BigInt send, BigInt get, BigInt? leastSend, BigInt? leastGet) {
  if (leastSend == null || leastGet == null || send <= BigInt.zero || get <= BigInt.zero) return null;
  final other = (leastGet * send + get - BigInt.one) ~/ get;
  final least = other > leastSend ? other : leastSend;
  if (least <= BigInt.zero) return null;
  // rounded up to four figures, so that it reads easily and is always enough
  final digits = least.toString().length;
  final step = BigInt.from(10).pow(digits > 4 ? digits - 4 : 0);
  return (least + step - BigInt.one) ~/ step * step;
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
