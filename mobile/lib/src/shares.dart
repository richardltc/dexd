import 'package:flutter/material.dart';

import 'models.dart';
import 'rate.dart';

/// `percent` of `max`, rounded down. All of it at 100.
BigInt shareOf(BigInt max, int percent) => max * BigInt.from(percent) ~/ BigInt.from(100);

/// What share of `max` an amount is, to the nearest percent: 100 only for all of it or more.
int percentOf(BigInt units, BigInt max) {
  if (units >= max) return 100;
  final p = ((units * BigInt.from(200) + max) ~/ (max * BigInt.two)).toInt();
  return p > 99 ? 99 : p;
}

/// How much of a coin to send: 25, 50, 75 or 100% of what is free, and a slider. It writes in `amount`, and follows what
/// is typed there.
class SharePicker extends StatefulWidget {
  const SharePicker({super.key, required this.coin, required this.max, required this.amount});

  final String coin;

  /// The most that can be sent. `null` while that is not known.
  final BigInt? max;
  final TextEditingController amount;

  @override
  State<SharePicker> createState() => _SharePickerState();
}

class _SharePickerState extends State<SharePicker> {
  /// Where the hand holds the slider: it stays there, however the amount rounds.
  double? _held;

  @override
  void didUpdateWidget(SharePicker old) {
    super.didUpdateWidget(old);
    if (widget.coin != old.coin || (widget.max ?? BigInt.zero) == BigInt.zero) _held = null;
  }

  void _set(int percent) {
    final units = shareOf(widget.max!, percent);
    final text = units > BigInt.zero ? formatUnits(units) : '';
    widget.amount.value = TextEditingValue(text: text, selection: TextSelection.collapsed(offset: text.length));
  }

  String _note(BigInt? max, BigInt? typed, int percent) {
    final coin = widget.coin;
    if (max == null) return '';
    if (max == BigInt.zero) return 'No $coin is free to send. Your offers and the network fee come off your balance first.';
    if (typed == null) return '100% is ${formatUnits(max)} $coin: all that is free, less the network fee.';
    if (typed > max) return 'That is more than the ${formatUnits(max)} $coin that is free to send.';
    return '${percent == 0 ? 'Less than 1%' : '$percent%'} of the ${formatUnits(max)} $coin you can send.';
  }

  @override
  Widget build(BuildContext context) => ListenableBuilder(
        listenable: widget.amount,
        builder: (context, _) {
          final max = widget.max;
          final usable = max != null && max > BigInt.zero;
          final typed = parseAmount(widget.amount.text);
          final percent = usable && typed != null ? percentOf(typed, max) : 0;
          final within = usable && typed != null && typed <= max;
          final theme = Theme.of(context);
          final note = _note(max, typed, percent);
          return Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Row(
                children: [
                  for (final p in const [25, 50, 75, 100]) ...[
                    if (p > 25) const SizedBox(width: 8),
                    Expanded(child: _button(p, usable, within && typed == shareOf(max, p), theme.colorScheme)),
                  ],
                ],
              ),
              Slider(
                value: _held ?? percent.toDouble(),
                max: 100,
                divisions: 100,
                label: '${(_held ?? percent).round()}%',
                semanticFormatterCallback: (v) => '${v.round()}% of your free ${widget.coin}',
                onChangeStart: usable ? (v) => setState(() => _held = v) : null,
                onChangeEnd: usable ? (_) => setState(() => _held = null) : null,
                onChanged: usable
                    ? (v) {
                        if (_held != null) _held = v;
                        _set(v.round());
                      }
                    : null,
              ),
              if (note.isNotEmpty)
                Text(
                  note,
                  style: theme.textTheme.bodySmall?.copyWith(
                    color: theme.colorScheme.onSurfaceVariant,
                    fontFeatures: const [FontFeature.tabularFigures()],
                  ),
                ),
            ],
          );
        },
      );

  Widget _button(int percent, bool usable, bool chosen, ColorScheme scheme) => Semantics(
        selected: chosen,
        child: OutlinedButton(
          style: OutlinedButton.styleFrom(
            padding: EdgeInsets.zero,
            backgroundColor: chosen ? scheme.primary : null,
            foregroundColor: chosen ? scheme.onPrimary : null,
          ),
          onPressed: usable ? () => _set(percent) : null,
          child: Text('$percent%', semanticsLabel: 'Send $percent% of your free ${widget.coin}'),
        ),
      );
}
