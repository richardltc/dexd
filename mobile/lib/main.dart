import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'src/home.dart';
import 'src/models.dart';
import 'src/offers.dart';
import 'src/people.dart';
import 'src/rate.dart';
import 'src/rust_bridge.dart';
import 'src/shares.dart';
import 'src/swaps.dart';
import 'src/wallet.dart';

const _appChannel = MethodChannel('io.dexd/app');

void main() {
  runApp(const DexMobileApp());
}

const _supportedCoins = <(String, String)>[
  ('BTC', 'Bitcoin'),
  ('LTC', 'Litecoin'),
  ('RDD', 'ReddCoin'),
  ('DIVI', 'Divi'),
];

class _CoinIcon extends StatelessWidget {
  const _CoinIcon({required this.ticker, this.size = 28});

  final String ticker;
  final double size;

  @override
  Widget build(BuildContext context) {
    return Image.asset(
      'assets/coins/${ticker.toLowerCase()}.png',
      width: size,
      height: size,
      fit: BoxFit.contain,
      errorBuilder: (_, _, _) => CircleAvatar(
        radius: size / 2,
        child: Text(ticker.isEmpty ? '?' : ticker.substring(0, 1)),
      ),
    );
  }
}

/// Non-custodial Flutter client for dexd (`docs/spec/09-phone-swaps.md`).
/// Uses a direct "You send → You get" model instead of buy/sell order-book jargon.
class DexMobileApp extends StatelessWidget {
  const DexMobileApp({super.key});

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'dexd mobile',
      debugShowCheckedModeBanner: false,
      themeMode: ThemeMode.system,
      theme: ThemeData(
        useMaterial3: true,
        colorScheme: ColorScheme.fromSeed(
          seedColor: const Color(0xFF1D4ED8),
          surface: const Color(0xFFFFFFFF),
        ),
        scaffoldBackgroundColor: const Color(0xFFF6F7F9),
      ),
      darkTheme: ThemeData(
        useMaterial3: true,
        colorScheme: ColorScheme.fromSeed(
          seedColor: const Color(0xFF7EA2FF),
          brightness: Brightness.dark,
          surface: const Color(0xFF181B21),
        ),
        scaffoldBackgroundColor: const Color(0xFF101216),
      ),
      home: const _HomeShell(),
    );
  }
}

class _HomeShell extends StatefulWidget {
  const _HomeShell();

  @override
  State<_HomeShell> createState() => _HomeShellState();
}

class _HomeShellState extends State<_HomeShell> with WidgetsBindingObserver {
  static const _homeTab = 0, _swapTab = 1, _walletTab = 2, _settingsTab = 3;
  int _tab = _homeTab;
  /// The coins chosen on Home for the Swap tab to open with.
  SwapStart? _swapStart;

  /// The swaps have been read at least once: an empty list means there are none.
  bool _swapsRead = false;
  Map<String, ChainTip> _tips = const {};
  /// Offers heard straight from other dexd users, and how many of them this phone is connected to.
  List<MarketOrder> _offers = const [];
  int _dexPeers = 0;

  /// Set for a moment after connecting: the other dexds have not had time to send their offers, so it is too soon to say
  /// that there are none.
  Timer? _lookingForOffers;
  /// Why there are none, as the core reports it.
  String? _peersProblem;

  /// Offers left out because their makers are not saved.
  int _hiddenOffers = 0;
  Timer? _peersTimer;

  /// After opening the app the other dexds send their offers within seconds: asked for more often until they are here.
  Timer? _soonTimer;
  DateTime _openedAt = DateTime.now();
  bool _askingPeers = false;
  /// Swaps this phone has run, newest first, as its own engine reports them.
  final _swaps = ValueNotifier<List<Swap>>(const []);
  /// Offers made on this phone.
  List<MyOffer> _mine = const [];
  String _lastHeard = '';
  String _lastWallet = '';
  String? _walletPath;
  String? _settingsPath;
  bool _walletExists = false;
  bool _backupConfirmed = false;
  /// The recovery words are on screen only after the user asks for them.
  bool _showWords = false;
  bool _biometricsAvailable = false;
  bool _biometricsEnabled = false;
  int _autoLockMinutes = 5;
  DateTime? _pausedAt;
  Map<String, int> _addressIndexes = const {};
  /// When the wallet was first used (seconds since 1970): the phone reads the chain from here for its own coins.
  int? _walletSince;
  /// Where no date was given: for each coin, one an older version of the app took from the oldest coin its gateway reported.
  Map<String, int> _guessedSince = {};
  String? _walletWords;
  /// Per coin, anything worth saying about its balance.
  Map<String, String> _notes = const {};
  /// Coins still being followed up to the present, or read for this wallet.
  Set<String> _busy = const {};
  /// Why the wallet cannot be shown, when the core says so.
  String? _walletProblem;
  Timer? _stopChains;
  bool _inBackground = false;
  Map<String, String> _addresses = const {};
  Map<String, BigInt> _confirmedBalances = const {};

  /// The most of each coin a swap or an offer can send.
  Map<String, BigInt> _free = const {};
  Map<String, BigInt> _claimFees = const {};
  Map<String, BigInt> _least = const {};
  Map<String, BigInt> _pendingBalances = const {};
  Map<String, Claims> _claims = const {};
  /// The last checked balance of each coin and when it was seen (seconds since 1970), to show while the wallet is
  /// locked. Display only: nothing spends from it.
  Map<String, (BigInt, int)> _lastBalances = {};
  String? _lastBalancesPath;
  List<WalletTx> _txHistory = const [];
  /// Payments seen coming in while a Receive screen was open, not yet in a block. Shown, never counted as money.
  Map<String, List<WalletTx>> _incoming = {};

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    _initAppState();
    _askPeers();
    _peersTimer = Timer.periodic(const Duration(seconds: 5), (_) => _askPeers());
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _peersTimer?.cancel();
    _soonTimer?.cancel();
    _stopChains?.cancel();
    _swaps.dispose();
    _lookingForOffers?.cancel();
    super.dispose();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.paused || state == AppLifecycleState.inactive) {
      _pausedAt ??= DateTime.now();
      // gone before the app switcher takes its picture
      if (_showWords) setState(() => _showWords = false);
    }
    if (state == AppLifecycleState.paused) {
      // In the background nothing is polled. Header connections are kept for a short while, so that
      // switching to another app and back costs nothing.
      _inBackground = true;
      _stopChains?.cancel();
      _stopChains = Timer(const Duration(minutes: 2), chainsStopInBackground);
    } else if (state == AppLifecycleState.resumed) {
      _stopChains?.cancel();
      if (_inBackground) {
        _inBackground = false;
        _openedAt = DateTime.now();
        unawaited(_askPeers());
      }
      final pausedAt = _pausedAt;
      _pausedAt = null;
      if (pausedAt != null && _walletWords != null && _autoLockMinutes > 0) {
        if (DateTime.now().difference(pausedAt) >= Duration(minutes: _autoLockMinutes)) {
          // an offer that is up needs the keys, or nobody could take it: only the screens are locked then
          _lockWallet(keepOffers: _mine.any((o) => o.live));
        }
      }
    }
  }

  Future<void> _initAppState() async {
    final core = DexRustCore.tryOpen();
    try {
      final dir = await _appChannel.invokeMethod<String>('getFilesDir');
      if (dir == null || dir.isEmpty) return;
      final walletPath = '$dir/wallet.dexw';
      core?.chainsInit(dir);
      final settingsPath = '$dir/settings.json';
      await _loadLastBalances();
      int savedAutoLock = _autoLockMinutes;
      final savedIndexes = <String, int>{};
      int? savedSince;
      bool savedBackup = false;
      final savedGuesses = <String, int>{};
      final settingsFile = File(settingsPath);
      if (await settingsFile.exists()) {
        final raw = await settingsFile.readAsString();
        final map = jsonDecode(raw) as Map<String, dynamic>;
        savedAutoLock = (map['auto_lock_mins'] as num?)?.toInt() ?? 5;
        savedSince = (map['wallet_since'] as num?)?.toInt();
        savedBackup = (map['backup_confirmed'] as bool?) ?? false;
        final rawGuesses = map['guessed_since'];
        if (rawGuesses is Map) {
          rawGuesses.forEach((k, v) => savedGuesses[k as String] = (v as num).toInt());
        }
        // the first test build kept Litecoin's guess as the wallet's date
        if (map['wallet_since_guessed'] == true && savedSince != null) {
          savedGuesses['LTC'] = savedSince;
          savedSince = null;
        }
        final rawIdx = map['address_indexes'];
        if (rawIdx is Map) {
          for (final entry in rawIdx.entries) {
            final v = entry.value;
            if (v is num && v >= 0) savedIndexes[entry.key.toString()] = v.toInt();
          }
        }
      }
      bool bioAvailable = false;
      bool bioEnabled = false;
      try {
        bioAvailable = await _appChannel.invokeMethod<bool>('canUseBiometrics') ?? false;
        bioEnabled = await _appChannel.invokeMethod<bool>('hasBiometricKey') ?? false;
      } catch (_) {}
      if (!mounted) return;
      setState(() {
        _walletPath = walletPath;
        _settingsPath = settingsPath;
        _autoLockMinutes = savedAutoLock;
        _addressIndexes = savedIndexes;
        _walletSince = savedSince;
        _backupConfirmed = savedBackup;
        _guessedSince = savedGuesses;
        _biometricsAvailable = bioAvailable;
        _biometricsEnabled = bioEnabled;
        if (core != null) {
          _walletExists = core.walletExists(walletPath);
        }
      });
    } catch (_) {}
  }

  Future<void> _loadLastBalances() async {
    try {
      final dir = await _appChannel.invokeMethod<String>('getNoBackupDir');
      if (dir == null || dir.isEmpty) return;
      _lastBalancesPath = '$dir/balances.json';
      final map = jsonDecode(await File(_lastBalancesPath!).readAsString()) as Map<String, dynamic>;
      final saved = <String, (BigInt, int)>{
        for (final e in map.entries) e.key: (BigInt.parse(e.value['units'] as String), (e.value['at'] as num).toInt()),
      };
      if (mounted) setState(() => _lastBalances = saved);
    } catch (_) {
      // nothing saved yet
    }
  }

  /// Notes a balance whose coins have all been checked. Written to disk only when the figure changes.
  void _remember(String ticker, BigInt total) {
    final changed = _lastBalances[ticker]?.$1 != total;
    _lastBalances = {..._lastBalances, ticker: (total, DateTime.now().millisecondsSinceEpoch ~/ 1000)};
    if (changed) unawaited(_saveLastBalances());
  }

  Future<void> _saveLastBalances() async {
    final path = _lastBalancesPath;
    if (path == null) return;
    try {
      await File(path).writeAsString(jsonEncode({
        for (final e in _lastBalances.entries) e.key: {'units': e.value.$1.toString(), 'at': e.value.$2},
      }));
    } catch (_) {}
  }

  /// For another wallet: what was seen belongs to the old one.
  void _forgetLastBalances() {
    _lastBalances = {};
    unawaited(_saveLastBalances());
  }

  Future<void> _persistSettings() async {
    final path = _settingsPath;
    if (path == null) return;
    try {
      await File(path).writeAsString(jsonEncode({
        'auto_lock_mins': _autoLockMinutes,
        'address_indexes': _addressIndexes,
        if (_walletSince != null) 'wallet_since': _walletSince,
        'guessed_since': _guessedSince,
        'backup_confirmed': _backupConfirmed,
      }));
    } catch (_) {}
  }

  Future<void> _setAutoLockMinutes(int minutes) async {
    setState(() => _autoLockMinutes = minutes);
    await _persistSettings();
  }

  Future<void> _askPeers() async {
    final state = WidgetsBinding.instance.lifecycleState;
    // never restarts the connections while the app is away
    if (_askingPeers || (state != null && state != AppLifecycleState.resumed)) return;
    _askingPeers = true;
    try {
      if (_walletPath != null) await _askWallet();
      final result = await peerOffersInBackground();
      if (!mounted || result == null) return;
      final heard = jsonEncode(result);
      if (heard == _lastHeard) return; // nothing new: leave the screen alone
      _lastHeard = heard;
      final peers = (result['peers'] as num).toInt();
      if (_dexPeers == 0 && peers > 0) {
        _lookingForOffers?.cancel();
        _lookingForOffers = Timer(const Duration(seconds: 10), () {
          if (mounted) setState(() => _lookingForOffers = null);
        });
      }
      setState(() {
        _dexPeers = peers;
        _peersProblem = result['problem'] as String?;
        _hiddenOffers = (result['hidden'] as num?)?.toInt() ?? 0;
        _offers = [
          for (final o in (result['offers'] as List<dynamic>).cast<Map<String, dynamic>>())
            MarketOrder(
              orderId: o['order_id'] as String,
              pair: o['pair'] as String,
              giveCoin: o['give_coin'] as String,
              giveUnits: BigInt.parse(o['give_units'] as String),
              getCoin: o['get_coin'] as String,
              getUnits: BigInt.parse(o['get_units'] as String),
              expiresAt: (o['expires_at'] as num).toInt(),
              leastGiveUnits: BigInt.parse(o['least_give_units'] as String),
              leastGetUnits: BigInt.parse(o['least_get_units'] as String),
              person: Person.maybe(o['person']),
            ),
        ];
      });
    } finally {
      _askingPeers = false;
      _soonTimer?.cancel();
      if (mounted && _offers.isEmpty && DateTime.now().difference(_openedAt).inSeconds < 30) {
        _soonTimer = Timer(const Duration(seconds: 1), _askPeers);
      }
    }
  }

  /// Opens the wallet in the phone's own dexd. What this app knew before is given along: the addresses it has given out,
  /// so that none is given twice, and the date to read each chain from.
  Future<void> _useWallet(String words) => callSwaps('wallet.use', {
        'words': words,
        'backup_confirmed': _backupConfirmed,
        'given_out': {for (final (ticker, _) in _supportedCoins) ticker: (_addressIndexes[ticker] ?? 0) + 1},
        'since': {
          for (final (ticker, _) in _supportedCoins)
            if ((_walletSince ?? _guessedSince[ticker]) != null) ticker: _walletSince ?? _guessedSince[ticker],
        },
      });

  /// Balances, transactions and swaps, as the phone's own dexd reports them.
  Future<void> _askWallet() async {
    try {
      var state = await callSwaps('app.state') as Map<String, dynamic>;
      final words = _walletWords;
      // it starts with its wallet locked, also after a rest in the background
      if (state['unlocked'] != true && words != null) {
        await _useWallet(words);
        state = await callSwaps('app.state') as Map<String, dynamic>;
      }
      // locked, or unlocked, while this ran: the next answer fits
      if (!mounted || _walletWords != words) return;
      _swaps.value = [for (final s in (state['swaps'] as List).cast<Map<String, dynamic>>()) Swap.fromJson(s)];
      if (_swaps.value.any((s) => !s.finished && !s.waitsForRefund)) unawaited(_keepSwapping());
      final mine = [for (final o in (state['offers'] as List? ?? const []).cast<Map<String, dynamic>>()) MyOffer.fromJson(o)];
      if (mine.any((o) => o.live)) unawaited(_keepSwapping());
      final view = WalletView.fromState(state);
      final said = jsonEncode([state['unlocked'], state['balances'], state['coins'], state['transactions'], state['offers'], words != null]);
      if (said == _lastWallet) return; // nothing new: leave the screen alone
      _lastWallet = said;
      setState(() {
        _swapsRead = true;
        _walletProblem = null;
        _tips = view.tips;
        _busy = view.busy;
        // locked or not: seeing what the wallet holds needs no password
        _notes = view.notes;
        _mine = mine;
        _confirmedBalances = view.balances;
        _free = view.free;
        _claimFees = view.claimFees;
        _least = view.least;
        _pendingBalances = view.returning;
        _claims = view.claims;
        _txHistory = withIncoming(view.history, _incoming.values.expand((rows) => rows));
        for (final MapEntry(key: ticker, value: total) in view.balances.entries) {
          if (view.returning[ticker] == BigInt.zero && !view.busy.contains(ticker)) _remember(ticker, total);
        }
      });
    } on SwapError catch (e) {
      debugPrint('wallet: $e');
      _lastWallet = '';
      if (mounted) setState(() => _walletProblem = '$e');
    }
  }

  /// Android's own service keeps a swap going, and an offer up, while the screen is off. It ends by itself when there is nothing to do.
  Future<void> _keepSwapping() async {
    try {
      await _appChannel.invokeMethod<bool>('swapServiceStart', {'network': appNetwork, 'test_net': appTestNet});
    } on PlatformException catch (e) {
      debugPrint('swap service: $e');
    } on MissingPluginException {
      // not on Android
    }
  }

  /// What starting a swap or putting up an offer needs: an unlocked wallet whose words were written down.
  Future<bool> _readyToSwap() async {
    if (!_walletExists) {
      _say('Create a wallet first.');
      setState(() => _tab = _walletTab);
      return false;
    }
    // asked here, so that what was typed stays and the swap goes on afterwards
    if (_walletWords == null) await _unlock();
    if (!mounted || _walletWords == null) return false;
    if (!_backupConfirmed) {
      _say('Confirm your recovery words first. Without them, a lost phone means lost coins.');
      setState(() => _tab = _walletTab);
      return false;
    }
    try {
      await _useWallet(_walletWords!);
    } on SwapError catch (e) {
      _say('$e');
      return false;
    }
    return mounted;
  }

  Future<void> _startSwap(String give, String get, String? offer) async {
    if (!await _readyToSwap() || !mounted) return;
    final started = await reviewSwap(context, give: give, get: get, offer: offer);
    if (started == null || started.isEmpty || !mounted) return;
    _swaps.value = [...started, ..._swaps.value];
    unawaited(_keepSwapping());
    setState(() => _tab = _homeTab);
    openSwap(context, started.first.id, _swaps, formatUnits);
  }

  /// What is left of `get` ("100 DIVI") once the network fee for collecting it is taken out, if that is known.
  String? _arriving(String get) {
    final [amount, coin] = get.split(' ');
    final (units, fee) = (parseAmount(amount), _claimFees[coin]);
    return units == null || fee == null || units <= fee ? null : 'about ${formatUnits(units - fee)} $coin';
  }

  Future<bool> _makeOffer(String give, String get, bool parts) async {
    if (!await _readyToSwap() || !mounted) return false;
    if (!await reviewOffer(context, give: give, get: get, parts: parts, arrives: _arriving(get)) || !mounted) return false;
    unawaited(_keepSwapping());
    setState(() => _tab = _homeTab);
    _say('Your offer is up. Other people can take it now.');
    unawaited(_askWallet());
    return true;
  }

  Future<void> _cancelOffer(MyOffer o) async {
    try {
      await callSwaps('offers.cancel', {'order_id': o.id});
      _say('Offer cancelled.');
    } on SwapError catch (e) {
      // taken or signed again a moment ago: what is shown next is right
      _say('$e');
    }
    await _askWallet();
  }

  Future<void> _getTestCoins(String coin) async {
    final address = _addresses[coin];
    if (address == null) return;
    try {
      await getTestCoins(coin, address);
      _say('Asked for test $coin. It arrives in about half a minute.');
    } catch (_) {
      if (mounted) _say('The test computer cannot be reached. Is this phone on the same Wi-Fi?');
    }
  }

  Future<void> _openPeople() async {
    await Navigator.push(context, MaterialPageRoute<void>(builder: (_) => const PeoplePage()));
    await _askPeers();
  }

  void _say(String text) => ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(text)));

  /// The engine forgets the keys too, at once or as soon as no swap needs them.
  Future<void> _lockEngine() async {
    try {
      final r = await callSwaps('wallet.lock') as Map<String, dynamic>;
      if (r['locked'] != true && mounted) _say('Locked. A swap still needs your keys, so they are kept for it until it no longer does.');
    } on SwapError catch (e) {
      debugPrint('lock: $e');
    }
  }

  /// Listens (or stops) for a payment to this coin's receive addresses, and adds what is seen to the list.
  Future<_Heard> _listen(String ticker, bool on) async {
    final reply = await listenInBackground(jsonEncode({'coin': ticker, 'on': on}));
    final rows = [
      for (final t in (reply?['seen'] as List<dynamic>? ?? const []).cast<Map<String, dynamic>>())
        WalletTx(
          coin: ticker,
          txid: t['txid'] as String,
          height: 0,
          confirmations: 0,
          deltaUnits: BigInt.parse(t['value_units'] as String),
          timestamp: (t['at'] as num).toInt(),
        ),
    ];
    // the wallet may have been locked while this ran
    if (mounted && _walletWords != null && rows.length > (_incoming[ticker]?.length ?? 0)) {
      setState(() {
        _incoming = {..._incoming, ticker: rows};
        _txHistory = withIncoming(_txHistory, rows);
      });
    }
    return (listening: reply?['listening'] == true, amounts: [for (final t in rows) t.deltaUnits]);
  }

  Future<void> _newReceiveAddress(String ticker) async {
    if (_walletWords == null) return;
    try {
      final given = await callSwaps('wallet.new_address', {'coin': ticker}) as Map<String, dynamic>;
      if (!mounted) return;
      setState(() {
        _addressIndexes = {..._addressIndexes, ticker: (given['index'] as num).toInt()};
        _addresses = {..._addresses, ticker: given['address'] as String};
      });
      await _persistSettings();
      _say('Generated new $ticker receive address.');
    } on SwapError catch (e) {
      if (mounted) _say('$e');
    }
  }

  /// Works out a payment, or makes it: signed and saved by the phone's own dexd before it leaves.
  Future<Payment> _pay(String ticker, String address, BigInt units, {required bool dryRun}) async {
    final reply = await callSwaps('wallet.send', {'coin': ticker, 'address': address, 'amount': formatUnits(units), 'dry_run': dryRun});
    if (!dryRun) unawaited(_askPeers());
    return Payment.fromJson(reply as Map<String, dynamic>);
  }

  /// Reads the chains again from a date the user gives.
  Future<void> _lookForOlderCoins() async {
    final date = await _promptFirstUse();
    if (date == null || !mounted) return;
    final from = date.subtract(const Duration(days: 7));
    try {
      await callSwaps('wallet.rescan', {'from': from.toIso8601String().substring(0, 10)});
      _walletSince = from.millisecondsSinceEpoch ~/ 1000;
      await _persistSettings();
      _say('Reading each chain from that date. The further back, the longer it takes.');
      unawaited(_askPeers());
    } on SwapError catch (e) {
      if (mounted) _say('$e');
    }
  }

  void _applyUnlockedWords(DexRustCore core, String words) {
    final addrs = <String, String>{};
    for (final (ticker, _) in _supportedCoins) {
      final idx = _addressIndexes[ticker] ?? 0;
      addrs[ticker] = core.receiveAddress(words: words, coin: ticker, index: idx);
    }
    setState(() {
      _walletExists = true;
      _walletWords = words;
      _addresses = addrs;
    });
    unawaited(_askPeers());
  }

  Future<(String, String)?> _promptRestore() async {
    final wordsCtrl = TextEditingController();
    final passCtrl = TextEditingController();
    final confirmCtrl = TextEditingController();
    String? errorText;
    final result = await showDialog<(String, String)>(
      context: context,
      builder: (ctx) => StatefulBuilder(
        builder: (ctx, setDialogState) => AlertDialog(
          title: const Text('Restore wallet'),
          content: SingleChildScrollView(
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                TextField(
                  controller: wordsCtrl,
                  maxLines: 3,
                  autofocus: true,
                  decoration: const InputDecoration(
                    labelText: '12 or 24 recovery words',
                    border: OutlineInputBorder(),
                  ),
                ),
                const SizedBox(height: 12),
                TextField(
                  controller: passCtrl,
                  obscureText: true,
                  decoration: const InputDecoration(
                    labelText: 'Password (minimum 8 characters)',
                    border: OutlineInputBorder(),
                  ),
                ),
                const SizedBox(height: 12),
                TextField(
                  controller: confirmCtrl,
                  obscureText: true,
                  decoration: const InputDecoration(
                    labelText: 'Confirm password',
                    border: OutlineInputBorder(),
                  ),
                ),
                if (errorText != null) ...[
                  const SizedBox(height: 10),
                  Align(
                    alignment: Alignment.centerLeft,
                    child: Text(
                      errorText!,
                      style: TextStyle(color: Theme.of(ctx).colorScheme.error, fontSize: 13),
                    ),
                  ),
                ],
              ],
            ),
          ),
          actions: [
            TextButton(onPressed: () => Navigator.pop(ctx), child: const Text('Cancel')),
            FilledButton(
              onPressed: () {
                if (passCtrl.text.length < 8) {
                  setDialogState(() => errorText = 'Password must be at least 8 characters.');
                  return;
                }
                if (passCtrl.text != confirmCtrl.text) {
                  setDialogState(() => errorText = 'Passwords do not match.');
                  return;
                }
                Navigator.pop(ctx, (wordsCtrl.text.trim(), passCtrl.text));
              },
              child: const Text('Restore'),
            ),
          ],
        ),
      ),
    );
    wordsCtrl.dispose();
    passCtrl.dispose();
    confirmCtrl.dispose();
    return result;
  }

  /// `null` when the user does not know.
  Future<DateTime?> _promptFirstUse() async {
    if (!mounted) return null;
    final now = DateTime.now();
    return showDatePicker(
      context: context,
      initialDate: now,
      firstDate: DateTime(2012),
      lastDate: now,
      initialDatePickerMode: DatePickerMode.year,
      helpText: 'Roughly when did you first use this wallet?',
      cancelText: "I don't know",
      confirmText: 'Use this date',
    );
  }

  Future<void> _restoreWallet() async {
    final core = DexRustCore.tryOpen();
    if (core == null || _walletPath == null) {
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(content: Text('Rust wallet core is only loaded on Android.')),
      );
      return;
    }
    final input = await _promptRestore();
    if (input == null) return;
    final (rawWords, password) = input;
    final normalized = rawWords.split(RegExp(r'\s+')).where((w) => w.isNotEmpty).join(' ');
    if (password.length < 8) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(content: Text('Password must be at least 8 characters.')),
      );
      return;
    }
    final saved = core.walletSaveNew(path: _walletPath!, words: normalized, password: password);
    if (!mounted) return;
    if (!saved) {
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(content: Text('Invalid recovery words or wallet already exists.')),
      );
      return;
    }
    final since = await _promptFirstUse();
    _forgetLastBalances();
    _addressIndexes = {};
    _walletSince = since == null ? null : since.millisecondsSinceEpoch ~/ 1000 - 7 * 86400;
    _guessedSince = {};
    _backupConfirmed = true;
    await _persistSettings();
    _applyUnlockedWords(core, normalized);
  }

  Future<void> _confirmBackup() async {
    final wordsText = _walletWords;
    if (wordsText == null) return;
    final words = wordsText.split(RegExp(r'\s+')).where((w) => w.isNotEmpty).toList();
    if (words.length < 3) return;
    setState(() => _showWords = false); // not left readable behind the questions
    // 3 evenly spaced 1-based positions, smallest first.
    final positions = <int>[1, (words.length ~/ 2) + 1, words.length];
    final ctrls = [for (var i = 0; i < 3; i++) TextEditingController()];
    final ok = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: const Text('Confirm backup'),
        content: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              const Text('Enter the requested words from your backup:'),
              const SizedBox(height: 12),
              for (var i = 0; i < 3; i++) ...[
                TextField(
                  controller: ctrls[i],
                  decoration: InputDecoration(
                    labelText: 'Word #${positions[i]}',
                    border: const OutlineInputBorder(),
                  ),
                ),
                if (i < 2) const SizedBox(height: 10),
              ],
            ],
          ),
        ),
        actions: [
          TextButton(onPressed: () => Navigator.pop(ctx, false), child: const Text('Cancel')),
          FilledButton(
            onPressed: () {
              final allMatch = [0, 1, 2].every(
                (i) => ctrls[i].text.trim().toLowerCase() == words[positions[i] - 1].toLowerCase(),
              );
              Navigator.pop(ctx, allMatch);
            },
            child: const Text('Verify'),
          ),
        ],
      ),
    );
    for (final c in ctrls) {
      c.dispose();
    }
    if (!mounted || ok == null) return;
    if (ok) {
      setState(() => _backupConfirmed = true);
      unawaited(_persistSettings());
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(content: Text('Backup confirmed.')),
      );
    } else {
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(content: Text('One or more words did not match. Please check your backup.')),
      );
    }
  }

  Future<String?> _promptPassword({
    required String title,
    required String action,
    bool confirm = false,
  }) async {
    final controller = TextEditingController();
    final confirmController = TextEditingController();
    String? errorText;
    final result = await showDialog<String>(
      context: context,
      builder: (ctx) => StatefulBuilder(
        builder: (ctx, setDialogState) => AlertDialog(
          title: Text(title),
          content: SingleChildScrollView(
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                TextField(
                  controller: controller,
                  obscureText: true,
                  autofocus: true,
                  decoration: const InputDecoration(
                    labelText: 'Password (minimum 8 characters)',
                    border: OutlineInputBorder(),
                  ),
                ),
                if (confirm) ...[
                  const SizedBox(height: 12),
                  TextField(
                    controller: confirmController,
                    obscureText: true,
                    decoration: const InputDecoration(
                      labelText: 'Confirm password',
                      border: OutlineInputBorder(),
                    ),
                  ),
                ],
                if (errorText != null) ...[
                  const SizedBox(height: 10),
                  Align(
                    alignment: Alignment.centerLeft,
                    child: Text(
                      errorText!,
                      style: TextStyle(color: Theme.of(ctx).colorScheme.error, fontSize: 13),
                    ),
                  ),
                ],
              ],
            ),
          ),
          actions: [
            TextButton(onPressed: () => Navigator.pop(ctx), child: const Text('Cancel')),
            FilledButton(
              onPressed: () {
                final pw = controller.text;
                if (confirm) {
                  if (pw.length < 8) {
                    setDialogState(() => errorText = 'Password must be at least 8 characters.');
                    return;
                  }
                  if (pw != confirmController.text) {
                    setDialogState(() => errorText = 'Passwords do not match.');
                    return;
                  }
                }
                Navigator.pop(ctx, pw);
              },
              child: Text(action),
            ),
          ],
        ),
      ),
    );
    controller.dispose();
    confirmController.dispose();
    return result;
  }

  Future<int?> _promptWordCount() async {
    int selected = 12;
    return showDialog<int>(
      context: context,
      builder: (ctx) => StatefulBuilder(
        builder: (ctx, setDialogState) => AlertDialog(
          title: const Text('Recovery phrase length'),
          content: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              const Text('Choose how many recovery words to generate for your new wallet.'),
              const SizedBox(height: 14),
              SegmentedButton<int>(
                segments: const [
                  ButtonSegment<int>(value: 12, label: Text('12 words')),
                  ButtonSegment<int>(value: 24, label: Text('24 words')),
                ],
                selected: {selected},
                onSelectionChanged: (s) => setDialogState(() => selected = s.first),
              ),
            ],
          ),
          actions: [
            TextButton(onPressed: () => Navigator.pop(ctx), child: const Text('Cancel')),
            FilledButton(onPressed: () => Navigator.pop(ctx, selected), child: const Text('Continue')),
          ],
        ),
      ),
    );
  }

  Future<void> _createWallet() async {
    final core = DexRustCore.tryOpen();
    if (core == null || _walletPath == null) {
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(content: Text('Rust wallet core is only loaded on Android.')),
      );
      return;
    }
    final wordCount = await _promptWordCount();
    if (wordCount == null || !mounted) return;
    final password = await _promptPassword(
      title: 'Create encrypted wallet',
      action: 'Create',
      confirm: true,
    );
    if (password == null || password.isEmpty) return;
    if (password.length < 8) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(content: Text('Password must be at least 8 characters.')),
      );
      return;
    }
    final words = core.generateWords(wordCount: wordCount);
    final saved = core.walletSaveNew(path: _walletPath!, words: words, password: password);
    if (!mounted) return;
    if (!saved) {
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(content: Text('Could not save wallet file.')),
      );
      return;
    }
    _forgetLastBalances();
    _walletSince = DateTime.now().millisecondsSinceEpoch ~/ 1000;
    _guessedSince = {};
    _backupConfirmed = false;
    await _persistSettings();
    _applyUnlockedWords(core, words);
  }

  /// Unlocks without leaving the screen: with a fingerprint or face if that is on, or else with the password.
  Future<void> _unlock() async {
    if (_biometricsEnabled) await _unlockWithBiometrics();
    if (mounted && _walletWords == null) await _unlockWallet();
  }

  Future<void> _unlockWallet() async {
    final core = DexRustCore.tryOpen();
    if (core == null || _walletPath == null) return;
    final password = await _promptPassword(title: 'Unlock wallet', action: 'Unlock');
    if (password == null || password.isEmpty) return;
    final words = core.walletUnlockWords(path: _walletPath!, password: password);
    if (!mounted) return;
    if (words == null) {
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(content: Text('Wrong password.')),
      );
      return;
    }
    _applyUnlockedWords(core, words);
  }

  Future<void> _unlockWithBiometrics() async {
    final core = DexRustCore.tryOpen();
    if (core == null || _walletPath == null) return;
    try {
      final password = await _appChannel.invokeMethod<String>('biometricLoadPassword');
      if (password == null || password.isEmpty) return;
      final words = core.walletUnlockWords(path: _walletPath!, password: password);
      if (!mounted) return;
      if (words == null) {
        ScaffoldMessenger.of(context).showSnackBar(
          const SnackBar(
            content: Text('Saved password did not unlock the wallet. Unlock with your password.'),
          ),
        );
        return;
      }
      _applyUnlockedWords(core, words);
    } on PlatformException catch (e) {
      if (!mounted) return;
      if (e.code == 'KEY_INVALIDATED' || e.code == 'NOT_CONFIGURED') {
        setState(() => _biometricsEnabled = false);
      }
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text(e.message ?? 'Biometric unlock failed.')),
      );
    }
  }

  Future<void> _setBiometricsEnabled(bool enable) async {
    if (!enable) {
      try {
        await _appChannel.invokeMethod<bool>('biometricClear');
      } catch (_) {}
      if (!mounted) return;
      setState(() => _biometricsEnabled = false);
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(content: Text('Biometric unlock disabled.')),
      );
      return;
    }
    final core = DexRustCore.tryOpen();
    if (core == null || _walletPath == null) return;
    final password = await _promptPassword(
      title: 'Enable biometric unlock',
      action: 'Verify',
    );
    if (password == null || password.isEmpty) return;
    final words = core.walletUnlockWords(path: _walletPath!, password: password);
    if (!mounted) return;
    if (words == null) {
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(content: Text('Wrong password.')),
      );
      return;
    }
    try {
      final saved = await _appChannel.invokeMethod<bool>(
        'biometricSavePassword',
        {'password': password},
      );
      if (!mounted) return;
      if (saved == true) {
        setState(() => _biometricsEnabled = true);
        ScaffoldMessenger.of(context).showSnackBar(
          const SnackBar(content: Text('Biometric unlock enabled.')),
        );
      }
    } on PlatformException catch (e) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text(e.message ?? 'Could not enable biometrics.')),
      );
    }
  }

  /// Locking hides the offers: asked first, as nobody would notice.
  Future<void> _sureToLock() async {
    final n = _mine.where((o) => o.live).length;
    if (n > 0) {
      final sure = await showDialog<bool>(
        context: context,
        builder: (ctx) => AlertDialog(
          title: Text(n == 1 ? 'Your offer will be hidden' : 'Your $n offers will be hidden'),
          content: Text('Nobody can take ${n == 1 ? 'it' : 'them'} until you unlock your wallet again.'),
          actions: [
            TextButton(onPressed: () => Navigator.pop(ctx, false), child: const Text('Stay unlocked')),
            FilledButton(onPressed: () => Navigator.pop(ctx, true), child: const Text('Lock')),
          ],
        ),
      );
      if (sure != true || !mounted) return;
    }
    _lockWallet();
  }

  void _lockWallet({bool keepOffers = false}) {
    unawaited(_saveLastBalances()); // with the latest times
    if (!keepOffers) unawaited(_lockEngine());
    setState(() {
      _walletWords = null;
      _showWords = false;
      _lastWallet = '';
      _addresses = const {};
    });
  }

  /// The Wallet tab with this coin's receive address open, or where a wallet is made or unlocked first.
  void _receive(String coin) {
    setState(() => _tab = _walletTab);
    if (_walletWords == null) {
      _say(_walletExists ? 'Unlock your wallet first.' : 'Create a wallet first.');
      return;
    }
    if (_addresses[coin] == null) return;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) _wallet()._showReceiveSheet(context, coin, _supportedCoins.firstWhere((c) => c.$1 == coin).$2);
    });
  }

  _WalletTab _wallet() => _WalletTab(
    problem: _walletProblem,
    tips: _tips,
    walletExists: _walletExists,
    backupConfirmed: _backupConfirmed,
    showWords: _showWords,
    onToggleWords: () => setState(() => _showWords = !_showWords),
    biometricsAvailable: _biometricsAvailable,
    biometricsEnabled: _biometricsEnabled,
    autoLockMinutes: _autoLockMinutes,
    walletWords: _walletWords,
    addresses: _addresses,
    addressIndexes: _addressIndexes,
    confirmedBalances: _confirmedBalances,
    pendingBalances: _pendingBalances,
    claims: _claims,
    lastBalances: _lastBalances,
    notes: _notes,
    busy: _busy,
    txHistory: _txHistory,
    onRefresh: _askPeers,
    onLookForOlderCoins: _lookForOlderCoins,
    onNewAddress: _newReceiveAddress,
    onPay: _pay,
    onListen: _listen,
    onAutoLockChanged: _setAutoLockMinutes,
    onCreateWallet: _createWallet,
    onRestoreWallet: _restoreWallet,
    onConfirmBackup: _confirmBackup,
    onUnlockWallet: _unlockWallet,
    onUnlockWithBiometrics: _unlockWithBiometrics,
    onToggleBiometrics: _setBiometricsEnabled,
    onLockWallet: () => unawaited(_sureToLock()),
  );

  @override
  Widget build(BuildContext context) {
    final looking = _dexPeers == 0 || (_lookingForOffers != null && _offers.isEmpty);
    final pages = <Widget>[
      HomeTab(
        coins: _supportedCoins,
        walletExists: _walletExists,
        locked: _walletExists && _walletWords == null,
        backupConfirmed: _backupConfirmed,
        balances: _confirmedBalances,
        pending: _pendingBalances,
        lastBalances: _lastBalances,
        notes: _notes,
        busy: _busy,
        offers: _offers,
        looking: looking,
        peers: _dexPeers,
        problem: _peersProblem,
        swaps: _swaps,
        mine: _mine,
        onCancel: (o) => unawaited(_cancelOffer(o)),
        network: _NetworkCard(peers: _dexPeers, offers: _offers),
        icon: (coin, size) => _CoinIcon(ticker: coin, size: size),
        asOf: _asOf,
        swapsRead: _swapsRead,
        onSwap: (send, get) => setState(() {
          _swapStart = (send: send, get: get, offer: false);
          _tab = _swapTab;
        }),
        onSetRate: (send, {get}) => setState(() {
          _swapStart = (send: send, get: get, offer: true);
          _tab = _swapTab;
        }),
        onReceive: _receive,
        onWallet: () => setState(() => _tab = _walletTab),
      ),
      _SwapTab(
        start: _swapStart,
        networkConnected: _dexPeers > 0,
        looking: looking,
        offers: _offers,
        hidden: _hiddenOffers,
        onPeople: _openPeople,
        onSaved: _askPeers,
        balances: _confirmedBalances,
        free: _free,
        claimFees: _claimFees,
        least: _least,
        checking: _busy,
        locked: _walletExists && _walletWords == null,
        lastBalances: _lastBalances,
        onOpenWallet: () => setState(() => _tab = _walletTab),
        onUnlock: _unlock,
        onSwap: _startSwap,
        onOffer: _makeOffer,
        onTestCoins: _getTestCoins,
      ),
      _wallet(),
      _SettingsTab(onPeople: _openPeople),
    ];
    final connected = _dexPeers > 0;
    final statusColor = connected ? Colors.green.shade600 : Theme.of(context).colorScheme.outline;
    return Scaffold(
      appBar: AppBar(
        title: Row(
          children: [
            ClipRRect(
              borderRadius: BorderRadius.circular(6),
              child: Image.asset('assets/coins/dexd.png', width: 26, height: 26),
            ),
            const SizedBox(width: 8),
            const Text(testCoins ? 'Test coins' : 'dexd mobile', style: TextStyle(fontWeight: FontWeight.w700)),
          ],
        ),
        actions: [
          Padding(
            padding: const EdgeInsets.only(right: 12),
            child: InkWell(
              borderRadius: BorderRadius.circular(999),
              onTap: () => setState(() => _tab = _settingsTab),
              child: Container(
                padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 5),
                decoration: BoxDecoration(
                  borderRadius: BorderRadius.circular(999),
                  border: Border.all(color: statusColor.withValues(alpha: 0.45)),
                ),
                child: Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Container(
                      width: 8,
                      height: 8,
                      decoration: BoxDecoration(color: statusColor, shape: BoxShape.circle),
                    ),
                    const SizedBox(width: 6),
                    Text(
                      connected ? 'Online' : 'Offline',
                      style: Theme.of(context).textTheme.labelSmall?.copyWith(fontWeight: FontWeight.w600),
                    ),
                  ],
                ),
              ),
            ),
          ),
        ],
      ),
      body: SafeArea(child: pages[_tab]),
      bottomNavigationBar: NavigationBar(
        selectedIndex: _tab,
        onDestinationSelected: (index) => setState(() {
          _tab = index;
          _swapStart = null;
          _showWords = false;
        }),
        destinations: const [
          NavigationDestination(
            icon: Icon(Icons.home_outlined),
            selectedIcon: Icon(Icons.home),
            label: 'Home',
          ),
          NavigationDestination(
            icon: Icon(Icons.swap_horiz_outlined),
            selectedIcon: Icon(Icons.swap_horiz),
            label: 'Swap',
          ),
          NavigationDestination(
            icon: Icon(Icons.account_balance_wallet_outlined),
            selectedIcon: Icon(Icons.account_balance_wallet),
            label: 'Wallet',
          ),
          NavigationDestination(
            icon: Icon(Icons.settings_outlined),
            selectedIcon: Icon(Icons.settings),
            label: 'Settings',
          ),
        ],
      ),
    );
  }
}

/// How the Swap tab opens: with which coins, and whether to set a rate of one's own.
typedef SwapStart = ({String? send, String? get, bool offer});

enum _SwapMode { now, offer }

/// "as of 14:05" today, "as of 22 Dec 14:05" before.
String _asOf(int seconds) {
  const months = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
  final t = DateTime.fromMillisecondsSinceEpoch(seconds * 1000);
  final now = DateTime.now();
  final time = '${t.hour.toString().padLeft(2, '0')}:${t.minute.toString().padLeft(2, '0')}';
  final today = t.year == now.year && t.month == now.month && t.day == now.day;
  final date = '${t.day} ${months[t.month - 1]}${t.year == now.year ? '' : ' ${t.year}'}';
  return today ? 'as of $time' : 'as of $date $time';
}

class _SwapTab extends StatefulWidget {
  const _SwapTab({
    required this.start,
    required this.networkConnected,
    required this.looking,
    required this.offers,
    required this.hidden,
    required this.onPeople,
    required this.onSaved,
    required this.balances,
    required this.free,
    required this.claimFees,
    required this.least,
    required this.checking,
    required this.locked,
    required this.lastBalances,
    required this.onOpenWallet,
    required this.onUnlock,
    required this.onSwap,
    required this.onOffer,
    required this.onTestCoins,
  });

  /// What to send and get at first, if chosen elsewhere.
  final SwapStart? start;
  final bool networkConnected;

  /// No offer has been heard yet, and it is too soon to say that there are none.
  final bool looking;
  final List<MarketOrder> offers;

  /// Offers left out because their makers are not saved.
  final int hidden;
  final VoidCallback onPeople;

  /// Someone was saved: the offers have a name to show.
  final Future<void> Function() onSaved;
  final Map<String, BigInt> balances;

  /// The most of each coin that can be sent, for the share buttons and slider.
  final Map<String, BigInt> free;
  final Map<String, BigInt> claimFees;

  /// The least of each coin that a swap may be for.
  final Map<String, BigInt> least;
  final Set<String> checking;
  final bool locked;
  final Map<String, (BigInt, int)> lastBalances;
  final VoidCallback onOpenWallet;
  final Future<void> Function() onUnlock;

  /// Reviews a swap: "228 RDD" for "DIVI", from one offer if its id is given.
  final Future<void> Function(String give, String get, String? offer) onSwap;

  /// Puts up an offer: "10 DIVI" for "1000 RDD", and whether parts of it may be taken. Says whether it is up.
  final Future<bool> Function(String give, String get, bool parts) onOffer;
  final Future<void> Function(String coin) onTestCoins;

  @override
  State<_SwapTab> createState() => _SwapTabState();
}

class _SwapTabState extends State<_SwapTab> {
  _SwapMode _mode = _SwapMode.now;
  String _fromCoin = 'LTC';
  String _toCoin = 'RDD';
  final _fromAmount = TextEditingController();
  final _toAmount = TextEditingController();

  /// "You get" was typed by hand in "Set my rate", so it is theirs: nothing here changes it.
  bool _getTyped = false;

  /// "You get" as "Add the fee" left it.
  String? _feeAddedTo;
  bool _parts = true;

  @override
  void initState() {
    super.initState();
    if (widget.start case final start?) {
      _fromCoin = start.send ?? (_fromCoin != start.get ? _fromCoin : _supportedCoins.firstWhere((c) => c.$1 != start.get).$1);
      _toCoin = start.get ?? (_toCoin != _fromCoin ? _toCoin : _supportedCoins.firstWhere((c) => c.$1 != _fromCoin).$1);
      if (start.offer) _mode = _SwapMode.offer;
    }
    // the suggestion follows what is typed
    _sentText = _fromAmount.text;
    _fromAmount.addListener(_limitSend);
    _fromAmount.addListener(_sendChanged);
    _fromAmount.addListener(_retype);
    _toAmount.addListener(_retype);
    _fromAmount.addListener(_keepQuote);
  }

  String _sentText = '';

  /// Told of the cursor moving too, which changes nothing.
  void _sendChanged() {
    if (_fromAmount.text == _sentText) return;
    _sentText = _fromAmount.text;
    _fillGet(sendChanged: true);
  }

  /// "Set my rate": fills in "You get" at the usual rate as a starting point, until they type their own. It is worked out
  /// again only for another amount to send, never because the offers changed: a figure must not move as it is agreed to.
  void _fillGet({bool sendChanged = false}) {
    if (_mode != _SwapMode.offer) return;
    if (sendChanged && _toAmount.text.isEmpty) _getTyped = false;
    if (_getTyped || (!sendChanged && _toAmount.text.isNotEmpty)) return;
    final send = parseAmount(_fromAmount.text);
    final get = send == null ? null : suggestedRate(widget.offers, _fromCoin, _toCoin)?.amountFor(send);
    final text = get == null || get <= BigInt.zero ? '' : formatUnits(tidyAmount(get));
    if (text != _toAmount.text) _toAmount.text = text;
  }

  /// The offer picked from the list, and that offer now if it is still there and what is typed takes it. Without one, the
  /// best offers are used.
  MarketOrder? _picked;
  MarketOrder? _pickedNow() {
    final (picked, send) = (_picked, parseAmount(_fromAmount.text));
    if (picked == null || send == null || _mode != _SwapMode.now) return null;
    final here = offersToTake(widget.offers, _fromCoin, _toCoin);
    final same = here.where((o) => o.orderId == picked.orderId).firstOrNull ?? here.where(picked.sameTerms).firstOrNull;
    return same != null && same.fits(send) ? same : null;
  }

  /// Picks one offer: fills in what it takes, unless what is typed takes it already.
  void _pick(MarketOrder o) {
    final max = _maxSend();
    if (max != null && max < o.leastGetUnits) {
      final messages = ScaffoldMessenger.of(context)..hideCurrentSnackBar();
      messages.showSnackBar(SnackBar(content: Text('This offer takes ${formatUnits(o.leastGetUnits)} $_fromCoin, and you have ${formatUnits(max)}.')));
      return;
    }
    setState(() => _picked = o);
    final send = parseAmount(_fromAmount.text);
    if (send == null || !o.fits(send)) _fromAmount.text = formatUnits(o.leastGetUnits);
    _keepQuote();
    unawaited(_scroll.animateTo(0, duration: const Duration(milliseconds: 250), curve: Curves.easeOut));
  }

  final _scroll = ScrollController();
  Timer? _quoteTimer;

  /// What the quote shown (or being asked for) is for: the amount, the coins and the offers there are.
  String _quoteFor = '';
  String? _quoteNote;
  bool _quoteFailed = false;
  DateTime _quoteAsked = DateTime(0);

  /// "Swap now": keeps "You get" at what the offers give for what is typed, as the phone's own dexd works it out, so it
  /// is what the review will say. Asked again only when the amount, the coins or the offers change.
  void _keepQuote() {
    if (_mode != _SwapMode.now) return;
    final send = parseAmount(_fromAmount.text);
    final (from, to) = (_fromCoin, _toCoin);
    final ids = [
      for (final o in widget.offers)
        if (o.giveCoin == to && o.getCoin == from) '${o.orderId}:${o.giveUnits}',
    ]..sort();
    final one = _pickedNow()?.orderId;
    final key = send == null || ids.isEmpty ? '' : '$send $from $to ${one ?? ids.join(' ')}';
    final again = _quoteFailed && DateTime.now().difference(_quoteAsked).inSeconds >= 15;
    if (key == _quoteFor && !again) return;
    _quoteTimer?.cancel();
    _quoteFor = key;
    _quoteFailed = false;
    _toAmount.clear(); // never an old answer beside a new amount
    setState(() => _quoteNote = key.isEmpty ? null : 'Working out what you get…');
    if (key.isEmpty) return;
    _quoteTimer = Timer(const Duration(milliseconds: 400), () async {
      _quoteAsked = DateTime.now();
      String note;
      var get = '';
      var failed = false;
      try {
        final q = await callSwaps('swap.quote', {'give': '${formatUnits(send!)} $from', 'get': to, 'order_id': ?one}) as Map<String, dynamic>;
        final gets = BigInt.from(q['get_units'] as int);
        get = formatUnits(gets);
        note = quoteNote(send, BigInt.from(q['give_units'] as int), gets, BigInt.from(q['receive_units'] as int), from, to);
      } on SwapError catch (e) {
        note = e.message.isEmpty ? 'No price right now.' : '${e.message[0].toUpperCase()}${e.message.substring(1)}${e.message.endsWith('.') ? '' : '.'}';
        failed = true;
      }
      if (!mounted || key != _quoteFor || _mode != _SwapMode.now) return;
      _toAmount.text = get;
      setState(() {
        _quoteNote = note;
        _quoteFailed = failed;
      });
    });
  }

  void _setMode(_SwapMode mode) {
    if (mode == _mode) return;
    _quoteTimer?.cancel();
    _quoteFor = '';
    _quoteFailed = false;
    _toAmount.clear();
    _getTyped = false;
    setState(() {
      _mode = mode;
      _quoteNote = null;
    });
    _fillGet();
    _keepQuote();
  }

  /// The most that can be sent: the wallet's balance. A coin still being checked may show too little for now, so the
  /// last figure seen counts too. `null` when no balance is known yet.
  BigInt? _maxSend() {
    final now = widget.balances[_fromCoin];
    final last = widget.lastBalances[_fromCoin]?.$1;
    if (now != null && !widget.checking.contains(_fromCoin)) return now;
    if (last == null) return null;
    return now != null && now > last ? now : last;
  }

  /// More than the wallet holds becomes all that it holds.
  void _limitSend() {
    final max = _maxSend();
    final typed = parseAmount(_fromAmount.text);
    if (max == null || typed == null || typed <= max) return;
    final text = formatUnits(max);
    _fromAmount.value = TextEditingValue(text: text, selection: TextSelection.collapsed(offset: text.length));
  }

  @override
  void didUpdateWidget(_SwapTab old) {
    super.didUpdateWidget(old);
    // a balance can go down: after the frame, as changing the text rebuilds
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      _limitSend();
      _fillGet();
      _keepQuote();
    });
  }

  void _retype() {
    if (_mode == _SwapMode.offer) setState(() {});
  }

  /// The least that can be sent: what the smallest offer takes and gives, or for an offer of one's own what network fees
  /// allow at its rate (the usual one until both amounts are there).
  (BigInt, BigInt?)? _leastSend(List<MarketOrder> matching) {
    if (_mode == _SwapMode.now) {
      if (matching.isEmpty) return null;
      final o = matching.reduce((a, b) => b.leastGetUnits < a.leastGetUnits ? b : a);
      return (o.leastGetUnits, o.leastGiveUnits);
    }
    final (send, get) = (parseAmount(_fromAmount.text), parseAmount(_toAmount.text));
    final usual = send == null || get == null ? suggestedRate(widget.offers, _fromCoin, _toCoin) : null;
    final (s, g) = send != null && get != null ? (send, get) : (usual?.den ?? BigInt.zero, usual?.num ?? BigInt.zero);
    final least = leastToSend(s, g, widget.least[_fromCoin], widget.least[_toCoin]);
    return least == null ? null : (least, null);
  }

  /// Under "You get" when setting a rate: what reaches the wallet, and a way to have the amount wanted arrive in full.
  List<Widget> _arrives(TextStyle? style, TextStyle? link) {
    final get = parseAmount(_toAmount.text);
    final fee = widget.claimFees[_toCoin];
    final added = _toAmount.text == _feeAddedTo;
    final note = arrivesNote(get, fee, _toCoin, added: added);
    if (note == null) return const [];
    return [
      Text(note, style: style),
      if (!added)
        InkWell(
          onTap: () {
            _feeAddedTo = formatUnits(get! + fee!);
            _getTyped = true;
            _toAmount.text = _feeAddedTo!;
          },
          child: Padding(padding: const EdgeInsets.symmetric(vertical: 6), child: Text('Add the fee', style: link)),
        ),
    ];
  }

  /// Under "You get" when setting a rate: an amount to start from, and a warning when what is typed is far from it.
  Widget _suggestion(TextStyle? style, TextStyle? link) {
    final rate = suggestedRate(widget.offers, _fromCoin, _toCoin);
    if (rate == null) {
      if (widget.looking) return Text('Looking for the usual rate…', style: style);
      return Text('Nobody has offered on these coins yet, so there is no usual rate to show. Check a price on an exchange first.', style: style);
    }
    final send = parseAmount(_fromAmount.text);
    if (send == null) {
      return Text(
        'Usual rate: ${rateWords(rate.num, rate.den, _fromCoin, _toCoin)}. Enter what you send to see what it comes to.',
        style: style,
      );
    }
    final suggested = tidyAmount(rate.amountFor(send));
    if (suggested <= BigInt.zero) return const SizedBox.shrink();
    final typed = parseAmount(_toAmount.text);
    final percent = typed == null ? BigInt.zero : (typed - suggested).abs() * BigInt.from(100) ~/ suggested;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text('Usual rate: ${rateWords(rate.num, rate.den, _fromCoin, _toCoin)}', style: style),
        Wrap(
          crossAxisAlignment: WrapCrossAlignment.center,
          spacing: 6,
          children: [
            Text('${formatUnits(send)} $_fromCoin is about ${formatUnits(suggested)} $_toCoin', style: style),
            if (typed != suggested)
              InkWell(
                onTap: () {
                  _getTyped = false;
                  _toAmount.text = formatUnits(suggested);
                },
                child: Padding(padding: const EdgeInsets.symmetric(vertical: 4, horizontal: 2), child: Text('Use this', style: link)),
              ),
          ],
        ),
        if (typed != null) Text('Your rate: ${rateWords(typed, send, _fromCoin, _toCoin)}', style: style),
        Text('From ${rate.basis}. A starting point, not advice.', style: style),
        if (typed != null && percent > BigInt.from(10))
          Text(
            typed > suggested
                ? 'You ask $percent% more than suggested, so nobody may take it.'
                : 'You ask $percent% less than suggested. Check before you publish.',
            style: style?.copyWith(color: Theme.of(context).colorScheme.error),
          ),
      ],
    );
  }

  void _choose(SwapOption o) {
    setState(() {
      if (o.send != _fromCoin) _fromAmount.clear();
      _fromCoin = o.send;
      _toCoin = o.get;
      _toAmount.clear();
    });
    _limitSend();
    _keepQuote();
  }

  /// "Swap now": every swap the offers make possible for the coin being sent, or the others when there are none.
  Widget _options(TextTheme text, TextStyle? small) {
    final all = swapOptions(widget.offers, _fromCoin);
    final here = all.where((o) => o.send == _fromCoin).toList();
    final shown = here.isNotEmpty ? here : all;
    return Card(
      margin: EdgeInsets.zero,
      child: Padding(
        padding: const EdgeInsets.all(14),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Text('What you can get for $_fromCoin now', style: text.titleSmall?.copyWith(fontWeight: FontWeight.w600)),
            const SizedBox(height: 6),
            if (widget.looking)
              Text('Looking for offers…', style: small)
            else if (here.isEmpty)
              Text(
                'Nobody is offering anything for $_fromCoin right now.${all.isEmpty ? ' There are no other offers either.' : ' Other swaps on offer:'}',
                style: small,
              ),
            if (!widget.looking)
              for (final o in shown)
                Padding(
                  padding: const EdgeInsets.only(top: 6),
                  child: Row(
                    children: [
                      _CoinIcon(ticker: o.send, size: 20),
                      const Icon(Icons.arrow_right_alt, size: 18),
                      _CoinIcon(ticker: o.get, size: 20),
                      const SizedBox(width: 10),
                      Expanded(
                        child: Column(
                          crossAxisAlignment: CrossAxisAlignment.start,
                          children: [
                            Text('${o.send} to ${o.get}', style: text.bodyMedium?.copyWith(fontWeight: FontWeight.w600)),
                            Text('${o.rate}${o.count == 1 ? '' : ' at best'} · up to ${formatUnits(o.units)} ${o.get}, from ${formatUnits(o.least)} ${o.send}', style: small),
                          ],
                        ),
                      ),
                      if (o.send == _fromCoin && o.get == _toCoin)
                        Padding(padding: const EdgeInsets.symmetric(horizontal: 12), child: Text('Chosen', style: small))
                      else
                        TextButton(
                          onPressed: () => _choose(o),
                          child: Text('Choose', semanticsLabel: 'Choose ${o.send} to ${o.get}'),
                        ),
                    ],
                  ),
                ),
          ],
        ),
      ),
    );
  }

  /// Who an offer is from, and a way to save them.
  Widget _who(Person p, TextStyle? small) => Row(
        children: [
          Flexible(child: Text('From ${p.text}', semanticsLabel: 'From ${p.spoken}', style: small)),
          if (p.name == null)
            TextButton(
              style: TextButton.styleFrom(padding: const EdgeInsets.symmetric(horizontal: 8), minimumSize: const Size(48, 32)),
              onPressed: () async {
                if (await askName(context, p.code) != null) await widget.onSaved();
              },
              child: Text('Save', style: small?.copyWith(color: Theme.of(context).colorScheme.primary, fontWeight: FontWeight.w600)),
            ),
        ],
      );

  /// "Swap now": each offer for the coins chosen, with what it takes, to pick one.
  Widget _toTake(List<MarketOrder> list, TextTheme text, TextStyle? small) {
    final picked = _pickedNow();
    return Card(
      margin: EdgeInsets.zero,
      child: Padding(
        padding: const EdgeInsets.all(14),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Text('$_toCoin you can get for $_fromCoin', style: text.titleSmall?.copyWith(fontWeight: FontWeight.w600)),
            for (final o in list.take(8))
              Padding(
                padding: const EdgeInsets.only(top: 6),
                child: Row(
                  children: [
                    Expanded(
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          Text(
                            '${formatUnits(o.giveUnits)} $_toCoin for ${formatUnits(o.getUnits)} $_fromCoin',
                            style: text.bodyMedium?.copyWith(fontWeight: FontWeight.w600),
                          ),
                          Text(
                            '${rateWords(o.giveUnits, o.getUnits, _fromCoin, _toCoin)} · ${o.whole ? 'all of it, in one swap' : 'or part of it, from ${formatUnits(o.leastGetUnits)} $_fromCoin'}',
                            style: small,
                          ),
                          if (o.person case final p?) _who(p, small),
                        ],
                      ),
                    ),
                    if (o.orderId == picked?.orderId)
                      Padding(padding: const EdgeInsets.symmetric(horizontal: 12), child: Text('Picked', style: small))
                    else
                      TextButton(
                        onPressed: () => _pick(o),
                        child: Text('Pick', semanticsLabel: 'Pick ${formatUnits(o.giveUnits)} $_toCoin for ${formatUnits(o.getUnits)} $_fromCoin'),
                      ),
                  ],
                ),
              ),
            if (list.length > 8) Padding(padding: const EdgeInsets.only(top: 6), child: Text('and ${list.length - 8} more', style: small)),
          ],
        ),
      ),
    );
  }

  /// "Set my rate": what other people offer on these two coins, best first.
  Widget _others(TextTheme text, TextStyle? small) {
    final same = offersToTake(widget.offers, _toCoin, _fromCoin);
    final take = offersToTake(widget.offers, _fromCoin, _toCoin);
    List<Widget> rows(String title, List<MarketOrder> list) => [
          Padding(
            padding: const EdgeInsets.only(top: 8, bottom: 2),
            child: Text(title, style: text.bodyMedium?.copyWith(fontWeight: FontWeight.w600)),
          ),
          for (final o in list.take(5))
            Row(
              children: [
                Expanded(child: Text(rateWords(o.giveUnits, o.getUnits, o.getCoin, o.giveCoin), style: small)),
                Text('${formatUnits(o.giveUnits)} ${o.giveCoin}', style: small),
              ],
            ),
          if (list.length > 5) Text('and ${list.length - 5} more', style: small),
        ];
    return Card(
      margin: EdgeInsets.zero,
      child: Padding(
        padding: const EdgeInsets.all(14),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Text("Other people's offers", style: text.titleSmall?.copyWith(fontWeight: FontWeight.w600)),
            if (same.isEmpty && take.isEmpty)
              Padding(
                padding: const EdgeInsets.only(top: 6),
                child: Text(
                  widget.looking ? 'Looking for offers…' : 'None for $_fromCoin and $_toCoin right now.',
                  style: small,
                ),
              ),
            if (same.isNotEmpty) ...rows('Also offering $_fromCoin for $_toCoin', same),
            if (take.isNotEmpty) ...[
              ...rows('Offering $_toCoin for your $_fromCoin', take),
              Align(
                alignment: AlignmentDirectional.centerStart,
                child: TextButton(onPressed: () => _setMode(_SwapMode.now), child: const Text('Swap now instead')),
              ),
            ],
          ],
        ),
      ),
    );
  }

  @override
  void dispose() {
    _quoteTimer?.cancel();
    _scroll.dispose();
    _fromAmount.dispose();
    _toAmount.dispose();
    super.dispose();
  }

  void _flipCoins() {
    setState(() {
      final oldFrom = _fromCoin;
      _fromCoin = _toCoin;
      _toCoin = oldFrom;
      final oldFromText = _fromAmount.text;
      _fromAmount.text = _toAmount.text;
      // one filled in is worked out again for the other way round
      _toAmount.text = _mode == _SwapMode.offer && !_getTyped ? '' : oldFromText;
    });
    _limitSend();
    _fillGet();
    _keepQuote();
  }

  void _selectFrom(String coin) {
    setState(() {
      if (coin == _toCoin) {
        _toCoin = _fromCoin;
      }
      if (coin != _fromCoin) {
        // an amount of one coin means nothing in another
        _fromAmount.clear();
        _toAmount.clear();
        _getTyped = false;
      }
      _fromCoin = coin;
    });
    _limitSend();
    _fillGet();
    _keepQuote();
  }

  void _selectTo(String coin) {
    setState(() {
      if (coin == _fromCoin) {
        _fromCoin = _toCoin;
        _fromAmount.clear();
      }
      if (coin != _toCoin) {
        _toAmount.clear();
        _getTyped = false;
      }
      _toCoin = coin;
    });
    _limitSend();
    _fillGet();
    _keepQuote();
  }

  void _onPrimaryAction() {
    final sendText = _fromAmount.text.trim();
    if (sendText.isEmpty) {
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text('Enter an amount of $_fromCoin to send.')),
      );
      return;
    }
    final isOffer = _mode == _SwapMode.offer;
    if (!isOffer) {
      if (parseAmount(sendText) == null) {
        ScaffoldMessenger.of(context).showSnackBar(const SnackBar(content: Text('Enter an amount greater than zero.')));
        return;
      }
      FocusScope.of(context).unfocus();
      unawaited(widget.onSwap('$sendText $_fromCoin', _toCoin, _pickedNow()?.orderId));
      return;
    }
    final getText = _toAmount.text.trim();
    if (getText.isEmpty) {
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text('Enter how much $_toCoin you want to receive.')),
      );
      return;
    }
    if (parseAmount(sendText) == null || parseAmount(getText) == null) {
      ScaffoldMessenger.of(context).showSnackBar(const SnackBar(content: Text('Enter both amounts, each greater than zero.')));
      return;
    }
    FocusScope.of(context).unfocus();
    unawaited(widget.onOffer('$sendText $_fromCoin', '$getText $_toCoin', _parts).then((up) {
      if (!up || !mounted) return;
      _getTyped = false;
      _fromAmount.clear();
      _toAmount.clear();
    }));
  }

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final textTheme = Theme.of(context).textTheme;

    // Offers where the maker gives `_toCoin` in exchange for `_fromCoin` (exact BigInt sum).
    final matching = offersToTake(widget.offers, _fromCoin, _toCoin);
    final availableToUnits = matching.fold<BigInt>(BigInt.zero, (sum, o) => sum + o.giveUnits);
    final smallStyle = textTheme.bodySmall?.copyWith(
      color: scheme.onSurfaceVariant,
      fontFeatures: const [FontFeature.tabularFigures()],
    );
    final linkStyle = textTheme.bodySmall?.copyWith(
      color: scheme.primary,
      fontWeight: FontWeight.w600,
      decoration: TextDecoration.underline,
    );

    final fromBalance = widget.balances[_fromCoin] ?? BigInt.zero;
    final last = widget.lastBalances[_fromCoin];
    final Widget fromMetaWidget = widget.locked
        ? Wrap(
            crossAxisAlignment: WrapCrossAlignment.center,
            spacing: 4,
            children: [
              Text(
                widget.balances.containsKey(_fromCoin)
                    ? 'Your balance: ${formatUnits(fromBalance)} $_fromCoin'
                    : last == null
                        ? 'Wallet locked'
                        : 'Your balance: ${formatUnits(last.$1)} $_fromCoin ${_asOf(last.$2)}',
                style: smallStyle,
              ),
              InkWell(onTap: () => unawaited(widget.onUnlock()), child: Text('Unlock', style: linkStyle)),
            ],
          )
        : Wrap(
      crossAxisAlignment: WrapCrossAlignment.center,
      spacing: 4,
      children: [
        Text(
          fromBalance > BigInt.zero
              ? 'Your balance: ${formatUnits(fromBalance)} $_fromCoin'
              : 'Your balance: 0 $_fromCoin · Add $_fromCoin to your wallet.',
          style: smallStyle,
        ),
        if (fromBalance == BigInt.zero)
          InkWell(
            onTap: widget.onOpenWallet,
            child: Text('Receive $_fromCoin', style: linkStyle),
          ),
        if (testCoins && (_fromCoin == 'LTC' || _fromCoin == 'BTC') && fromBalance == BigInt.zero)
          InkWell(
            onTap: () => unawaited(widget.onTestCoins(_fromCoin)),
            child: Text('Get test coins', style: linkStyle),
          ),
      ],
    );

    final Widget toMetaWidget = !widget.networkConnected
        ? Text('Connecting to the dexd network…', style: smallStyle)
        : matching.isNotEmpty
            ? Text(
                'Available: ${formatUnits(availableToUnits)} $_toCoin (${matching.length} ${matching.length == 1 ? 'offer' : 'offers'})',
                style: smallStyle,
              )
            : Text(widget.looking ? 'Looking for offers…' : 'No $_toCoin on offer for $_fromCoin right now.', style: smallStyle);
    // nothing to take: said where it cannot be missed, and the button does not pretend otherwise
    final dark = Theme.of(context).brightness == Brightness.dark;
    final warnColor = dark ? const Color(0xFFF2C96B) : const Color(0xFF854D0E); // as on dexd's own page
    final least = _leastSend(matching);
    final sending = parseAmount(_fromAmount.text);
    final nobody = _mode == _SwapMode.now && !widget.looking && matching.isEmpty;

    return ListView(
      controller: _scroll,
      padding: const EdgeInsets.all(16),
      children: [
        SegmentedButton<_SwapMode>(
          segments: const [
            ButtonSegment(value: _SwapMode.now, label: Text('Swap now')),
            ButtonSegment(value: _SwapMode.offer, label: Text('Set my rate')),
          ],
          selected: {_mode},
          onSelectionChanged: (sel) => _setMode(sel.first),
        ),
        const SizedBox(height: 16),
        Stack(
          alignment: Alignment.center,
          children: [
            Column(
              children: [
                _CoinAmountCard(
                  label: 'You send',
                  meta: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      fromMetaWidget,
                      if (least != null)
                        Text(
                          'Minimum: ${formatUnits(least.$1)} $_fromCoin${least.$2 == null ? '' : ' (gets ${formatUnits(least.$2!)} $_toCoin)'}',
                          style: sending != null && sending < least.$1 ? smallStyle?.copyWith(color: warnColor, fontWeight: FontWeight.w600) : smallStyle,
                        ),
                    ],
                  ),
                  coin: _fromCoin,
                  controller: _fromAmount,
                  hint: '0.0',
                  onCoinChanged: _selectFrom,
                ),
                const SizedBox(height: 20),
                _CoinAmountCard(
                  label: 'You get',
                  meta: _mode == _SwapMode.now && matching.isNotEmpty
                      ? Column(
                          crossAxisAlignment: CrossAxisAlignment.start,
                          children: [
                            Semantics(liveRegion: true, child: Text(_quoteNote ?? 'Enter what you send to see what you get, or pick an offer below.', style: _quoteFailed ? smallStyle?.copyWith(color: warnColor) : smallStyle)),
                            toMetaWidget,
                          ],
                        )
                      : _mode == _SwapMode.offer && _toAmount.text.isNotEmpty
                          ? Column(
                              crossAxisAlignment: CrossAxisAlignment.start,
                              children: [
                                if (!_getTyped) Text('Filled in at the usual rate. Change it if you like.', style: smallStyle),
                                ..._arrives(smallStyle, linkStyle),
                                toMetaWidget,
                              ],
                            )
                          : toMetaWidget,
                  readOnly: _mode == _SwapMode.now,
                  onTyped: () => setState(() => _getTyped = true),
                  coin: _toCoin,
                  controller: _toAmount,
                  hint: '0.0',
                  onCoinChanged: _selectTo,
                ),
              ],
            ),
            Material(
              color: scheme.surface,
              shape: CircleBorder(side: BorderSide(color: scheme.outlineVariant)),
              elevation: 1,
              child: IconButton(
                tooltip: 'Flip coins',
                onPressed: _flipCoins,
                icon: const Icon(Icons.swap_vert_rounded),
              ),
            ),
          ],
        ),
        // with nobody to swap with, what can be swapped matters more: it keeps the list below in sight
        if (!nobody) ...[
          const SizedBox(height: 12),
          SharePicker(coin: _fromCoin, max: widget.free[_fromCoin], amount: _fromAmount),
        ],
        if (_mode == _SwapMode.offer) ...[
          const SizedBox(height: 16),
          Card(
            margin: EdgeInsets.zero,
            child: Padding(
              padding: const EdgeInsets.all(14),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Text('The rate', style: textTheme.titleSmall?.copyWith(fontWeight: FontWeight.w600)),
                  const SizedBox(height: 6),
                  _suggestion(smallStyle, linkStyle),
                ],
              ),
            ),
          ),
        ],
        if (nobody) ...[
          const SizedBox(height: 16),
          Semantics(
            liveRegion: true,
            child: Container(
              padding: const EdgeInsets.all(14),
              decoration: BoxDecoration(color: dark ? const Color(0xFF352A0D) : const Color(0xFFFDF3D7), borderRadius: BorderRadius.circular(12)),
              child: Row(
                children: [
                  Icon(Icons.info_outline, color: warnColor),
                  const SizedBox(width: 10),
                  Expanded(
                    child: Text(
                      'Nobody is offering $_toCoin for $_fromCoin right now. Pick another swap below, or look again later.',
                      style: textTheme.bodyMedium?.copyWith(color: warnColor),
                    ),
                  ),
                ],
              ),
            ),
          ),
        ],
        const SizedBox(height: 16),
        Card(
          child: Padding(
            padding: const EdgeInsets.all(14),
            child: Column(
              children: [
                Row(
                  children: [
                    const Icon(Icons.compare_arrows_rounded, size: 18),
                    const SizedBox(width: 8),
                    Expanded(
                      child: Text(
                        '$_fromCoin → $_toCoin',
                        style: textTheme.titleSmall?.copyWith(fontWeight: FontWeight.w600),
                      ),
                    ),
                    Text(
                      widget.networkConnected ? 'dexd network' : 'Connecting…',
                      style: textTheme.bodySmall?.copyWith(
                        color: widget.networkConnected ? Colors.green.shade700 : scheme.onSurfaceVariant,
                      ),
                    ),
                  ],
                ),
                const SizedBox(height: 8),
                Row(
                  children: [
                    const Icon(Icons.shield_outlined, size: 18),
                    const SizedBox(width: 8),
                    Expanded(
                      child: Text(
                        'Keys stay on this device',
                        style: textTheme.bodySmall?.copyWith(color: scheme.onSurfaceVariant),
                      ),
                    ),
                  ],
                ),
              ],
            ),
          ),
        ),
        const SizedBox(height: 16),
        if (_mode == _SwapMode.offer) ...[
          SwitchListTile(
            contentPadding: EdgeInsets.zero,
            title: Text('Let people take part of it', style: textTheme.bodyMedium?.copyWith(fontWeight: FontWeight.w600)),
            subtitle: Text(_parts ? 'More people can take it. What is left stays on offer.' : 'Someone has to take all of it in one swap.', style: smallStyle),
            value: _parts,
            onChanged: (on) => setState(() => _parts = on),
          ),
          const SizedBox(height: 8),
        ],
        FilledButton(
          onPressed: nobody ? null : _onPrimaryAction,
          style: FilledButton.styleFrom(minimumSize: const Size.fromHeight(48)),
          child: Text(_mode == _SwapMode.offer ? 'Create offer' : nobody ? 'No offers to take' : 'Review swap'),
        ),
        const SizedBox(height: 16),
        if (widget.hidden > 0) ...[
          Card(
            margin: EdgeInsets.zero,
            child: ListTile(
              leading: const Icon(Icons.visibility_off_outlined),
              title: Text('${widget.hidden} ${widget.hidden == 1 ? 'offer is' : 'offers are'} hidden'),
              subtitle: const Text('You only want offers from people you saved. Tap to change that.'),
              onTap: widget.onPeople,
            ),
          ),
          const SizedBox(height: 12),
        ],
        if (_mode == _SwapMode.now && matching.isNotEmpty) ...[_toTake(matching, textTheme, smallStyle), const SizedBox(height: 12)],
        _mode == _SwapMode.now ? _options(textTheme, smallStyle) : _others(textTheme, smallStyle),
      ],
    );
  }
}

/// Digits and one decimal point, at most 8 decimals (a comma is taken as the point).
final _amountOnly = TextInputFormatter.withFunction((old, next) {
  final text = next.text.replaceAll(',', '.');
  return RegExp(r'^\d*(\.\d{0,8})?$').hasMatch(text) ? next.copyWith(text: text) : old;
});

class _CoinAmountCard extends StatelessWidget {
  const _CoinAmountCard({
    required this.label,
    required this.meta,
    required this.coin,
    required this.controller,
    required this.hint,
    required this.onCoinChanged,
    this.readOnly = false,
    this.onTyped,
  });

  /// Called when the amount is changed by hand, not by the app.
  final VoidCallback? onTyped;

  /// Shown, not typed: what a quote gives.
  final bool readOnly;
  final String label;
  final Widget meta;
  final String coin;
  final TextEditingController controller;
  final String hint;
  final ValueChanged<String> onCoinChanged;

  @override
  Widget build(BuildContext context) {
    final textTheme = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    return Card(
      margin: EdgeInsets.zero,
      child: Padding(
        padding: const EdgeInsets.fromLTRB(16, 12, 16, 14),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(label, style: textTheme.labelMedium?.copyWith(color: scheme.onSurfaceVariant)),
            const SizedBox(height: 8),
            Row(
              children: [
                DropdownButtonHideUnderline(
                  child: DropdownButton<String>(
                    value: coin,
                    items: [
                      for (final (ticker, _) in _supportedCoins)
                        DropdownMenuItem(
                          value: ticker,
                          child: Row(
                            mainAxisSize: MainAxisSize.min,
                            children: [
                              _CoinIcon(ticker: ticker, size: 22),
                              const SizedBox(width: 8),
                              Text(ticker, style: const TextStyle(fontWeight: FontWeight.w700)),
                            ],
                          ),
                        ),
                    ],
                    onChanged: (value) {
                      if (value != null) onCoinChanged(value);
                    },
                  ),
                ),
                const SizedBox(width: 12),
                Expanded(
                  child: TextField(
                    controller: controller,
                    readOnly: readOnly,
                    onChanged: (_) => onTyped?.call(),
                    inputFormatters: [_amountOnly],
                    keyboardType: const TextInputType.numberWithOptions(decimal: true),
                    textAlign: TextAlign.end,
                    style: textTheme.headlineSmall?.copyWith(
                      fontFeatures: const [FontFeature.tabularFigures()],
                    ),
                    decoration: InputDecoration(
                      border: InputBorder.none,
                      isDense: true,
                      hintText: hint,
                    ),
                  ),
                ),
              ],
            ),
            const SizedBox(height: 6),
            meta,
          ],
        ),
      ),
    );
  }
}

class _QrPainter extends CustomPainter {
  const _QrPainter({required this.rows});

  final List<String> rows;

  @override
  void paint(Canvas canvas, Size size) {
    if (rows.isEmpty) return;
    const quiet = 2;
    final count = rows.length + quiet * 2;
    final cell = size.shortestSide / count;
    final bg = Paint()..color = Colors.white;
    final fg = Paint()..color = Colors.black;
    canvas.drawRect(Rect.fromLTWH(0, 0, size.width, size.height), bg);
    for (var y = 0; y < rows.length; y++) {
      final row = rows[y];
      for (var x = 0; x < row.length; x++) {
        if (row.codeUnitAt(x) == 49) {
          canvas.drawRect(
            Rect.fromLTWH((x + quiet) * cell, (y + quiet) * cell, cell, cell),
            fg,
          );
        }
      }
    }
  }

  @override
  bool shouldRepaint(covariant _QrPainter oldDelegate) => oldDelegate.rows != rows;
}

class _WalletTab extends StatelessWidget {
  const _WalletTab({
    required this.problem,
    required this.tips,
    required this.walletExists,
    required this.backupConfirmed,
    required this.showWords,
    required this.onToggleWords,
    required this.biometricsAvailable,
    required this.biometricsEnabled,
    required this.autoLockMinutes,
    required this.walletWords,
    required this.addresses,
    required this.addressIndexes,
    required this.confirmedBalances,
    required this.pendingBalances,
    required this.claims,
    required this.lastBalances,
    required this.notes,
    required this.busy,
    required this.txHistory,
    required this.onRefresh,
    required this.onLookForOlderCoins,
    required this.onNewAddress,
    required this.onPay,
    required this.onListen,
    required this.onAutoLockChanged,
    required this.onCreateWallet,
    required this.onRestoreWallet,
    required this.onConfirmBackup,
    required this.onUnlockWallet,
    required this.onUnlockWithBiometrics,
    required this.onToggleBiometrics,
    required this.onLockWallet,
  });

  /// Why the wallet cannot be shown, if it cannot.
  final String? problem;
  final Map<String, ChainTip> tips;
  final bool walletExists;
  final bool backupConfirmed;
  final bool showWords;
  final VoidCallback onToggleWords;
  final bool biometricsAvailable;
  final bool biometricsEnabled;
  final int autoLockMinutes;
  final String? walletWords;
  final Map<String, String> addresses;
  final Map<String, int> addressIndexes;
  final Map<String, BigInt> confirmedBalances;
  final Map<String, BigInt> pendingBalances;
  final Map<String, Claims> claims;
  final Map<String, String> notes;
  final Map<String, (BigInt, int)> lastBalances;
  final Set<String> busy;
  final List<WalletTx> txHistory;
  final Future<void> Function() onRefresh;
  final VoidCallback onLookForOlderCoins;
  final Future<void> Function(String ticker) onNewAddress;
  final Future<Payment> Function(String coin, String address, BigInt units, {required bool dryRun}) onPay;
  final Future<_Heard> Function(String ticker, bool on) onListen;
  final ValueChanged<int> onAutoLockChanged;
  final VoidCallback onCreateWallet;
  final VoidCallback onRestoreWallet;
  final VoidCallback onConfirmBackup;
  final VoidCallback onUnlockWallet;
  final VoidCallback onUnlockWithBiometrics;
  final ValueChanged<bool> onToggleBiometrics;
  final VoidCallback onLockWallet;

  /// 3232254 as "3,232,254".
  String _thousands(int n) => n.toString().replaceAllMapped(
        RegExp(r'\B(?=(\d{3})+$)'),
        (_) => ',',
      );

  String _syncLabelFor(String ticker) {
    final tip = tips[ticker];
    if (tip == null) return 'Connecting…';
    final block = 'Block ${_thousands(tip.height)}';
    if (busy.contains(ticker)) return '$block · Syncing…';
    if (tip.time <= 0) return block;
    final ageSecs = DateTime.now().millisecondsSinceEpoch ~/ 1000 - tip.time;
    if (ageSecs < 900) return '$block · Synced';
    if (ageSecs < 3600) return '$block · Syncing, ${ageSecs ~/ 60}m behind';
    if (ageSecs < 86400) {
      final h = ageSecs ~/ 3600;
      final m = (ageSecs % 3600) ~/ 60;
      return '$block · Syncing, ${h}h ${m}m behind';
    }
    final d = ageSecs ~/ 86400;
    final h = (ageSecs % 86400) ~/ 3600;
    return '$block · Syncing, ${d}d ${h}h behind';
  }

  void _showReceiveSheet(BuildContext context, String ticker, String name) {
    final addr = addresses[ticker];
    if (addr == null || addr.isEmpty) {
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            walletExists
                ? 'Unlock your wallet first to view your $ticker receive address.'
                : 'Create or restore a wallet first to receive $ticker.',
          ),
        ),
      );
      return;
    }
    final qrRows = DexRustCore.tryOpen()?.qrRows(addr) ?? const <String>[];
    showModalBottomSheet<void>(
      context: context,
      showDragHandle: true,
      isScrollControlled: true,
      builder: (ctx) {
        final tt = Theme.of(ctx).textTheme;
        return SingleChildScrollView(
          padding: const EdgeInsets.fromLTRB(20, 4, 20, 24),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.center,
            children: [
              Row(
                mainAxisAlignment: MainAxisAlignment.center,
                children: [
                  _CoinIcon(ticker: ticker, size: 24),
                  const SizedBox(width: 8),
                  Text('Receive $name', style: tt.titleLarge),
                ],
              ),
              const SizedBox(height: 16),
              if (qrRows.isNotEmpty)
                Container(
                  padding: const EdgeInsets.all(10),
                  decoration: BoxDecoration(
                    color: Colors.white,
                    borderRadius: BorderRadius.circular(12),
                    border: Border.all(color: Theme.of(ctx).colorScheme.outlineVariant),
                  ),
                  child: CustomPaint(
                    size: const Size(190, 190),
                    painter: _QrPainter(rows: qrRows),
                  ),
                ),
              const SizedBox(height: 14),
              Text(
                'Address #${addressIndexes[ticker] ?? 0}',
                style: tt.bodySmall?.copyWith(color: Theme.of(ctx).colorScheme.onSurfaceVariant),
              ),
              const SizedBox(height: 4),
              SelectableText(
                addr,
                textAlign: TextAlign.center,
                style: const TextStyle(fontFamily: 'monospace', fontSize: 13),
              ),
              const SizedBox(height: 14),
              Row(
                mainAxisAlignment: MainAxisAlignment.center,
                children: [
                  OutlinedButton.icon(
                    onPressed: () async {
                      Navigator.pop(ctx);
                      await onNewAddress(ticker);
                    },
                    icon: const Icon(Icons.add_rounded, size: 18),
                    label: const Text('New address'),
                  ),
                  const SizedBox(width: 10),
                  FilledButton.icon(
                    onPressed: () {
                      Clipboard.setData(ClipboardData(text: addr));
                      Navigator.pop(ctx);
                      ScaffoldMessenger.of(context).showSnackBar(
                        SnackBar(content: Text('$ticker address copied.')),
                      );
                    },
                    icon: const Icon(Icons.copy_rounded, size: 18),
                    label: const Text('Copy address'),
                  ),
                ],
              ),
              if (walletWords != null) _AwaitPayment(ticker: ticker, onListen: onListen),
            ],
          ),
        );
      },
    );
  }

  void _showSendSheet(BuildContext context, String ticker, String name) {
    if (walletWords == null) {
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(
            walletExists
                ? 'Unlock your wallet first to send $ticker.'
                : 'Create or restore a wallet first to send $ticker.',
          ),
        ),
      );
      return;
    }
    final addrCtrl = TextEditingController();
    final amtCtrl = TextEditingController();
    String? errorText;
    Payment? preview;
    var dest = '';
    bool busyNow = false;

    showModalBottomSheet<void>(
      context: context,
      isScrollControlled: true,
      showDragHandle: true,
      builder: (ctx) => StatefulBuilder(
        builder: (ctx, setSheetState) {
          final tt = Theme.of(ctx).textTheme;
          final sc = Theme.of(ctx).colorScheme;
          return Padding(
            padding: EdgeInsets.fromLTRB(
              20,
              4,
              20,
              MediaQuery.of(ctx).viewInsets.bottom + 24,
            ),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Row(
                  children: [
                    _CoinIcon(ticker: ticker, size: 24),
                    const SizedBox(width: 8),
                    Text('Send $name', style: tt.titleLarge),
                  ],
                ),
                const SizedBox(height: 14),
                if (preview == null) ...[
                  TextField(
                    controller: addrCtrl,
                    decoration: InputDecoration(
                      labelText: 'Destination $ticker address',
                      border: const OutlineInputBorder(),
                    ),
                  ),
                  const SizedBox(height: 12),
                  TextField(
                    controller: amtCtrl,
                    keyboardType: const TextInputType.numberWithOptions(decimal: true),
                    decoration: InputDecoration(
                      labelText: 'Amount ($ticker)',
                      helperText: claims[ticker]?.sendHelp(ticker) ?? 'Available: ${formatUnits(confirmedBalances[ticker] ?? BigInt.zero)} $ticker',
                      helperMaxLines: 2,
                      border: const OutlineInputBorder(),
                    ),
                  ),
                  if (errorText != null) ...[
                    const SizedBox(height: 8),
                    Text(errorText!, style: TextStyle(color: sc.error, fontSize: 13)),
                  ],
                  const SizedBox(height: 14),
                  FilledButton.icon(
                    onPressed: busyNow
                        ? null
                        : () async {
                            dest = addrCtrl.text.trim();
                            final amtUnits = parseAmount(amtCtrl.text);
                            if (dest.isEmpty || amtUnits == null) {
                              setSheetState(() => errorText = 'Enter a valid destination address and amount.');
                              return;
                            }
                            setSheetState(() => busyNow = true);
                            try {
                              final payment = await onPay(ticker, dest, amtUnits, dryRun: true);
                              if (!ctx.mounted) return;
                              setSheetState(() {
                                busyNow = false;
                                errorText = null;
                                preview = payment;
                              });
                            } on SwapError catch (e) {
                              if (!ctx.mounted) return;
                              setSheetState(() {
                                busyNow = false;
                                errorText = '$e';
                              });
                            }
                          },
                    icon: const Icon(Icons.preview_rounded, size: 18),
                    label: Text('Preview send $ticker'),
                  ),
                ] else ...[
                  Container(
                    padding: const EdgeInsets.all(12),
                    decoration: BoxDecoration(
                      color: sc.surfaceContainerHighest.withValues(alpha: 0.45),
                      borderRadius: BorderRadius.circular(10),
                      border: Border.all(color: sc.outlineVariant.withValues(alpha: 0.6)),
                    ),
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text('Amount: ${formatUnits(preview!.amountUnits)} $ticker', style: const TextStyle(fontWeight: FontWeight.w600)),
                        const SizedBox(height: 4),
                        Text('Network fee: ${formatUnits(preview!.feeUnits)} $ticker'),
                        if (preview!.changeUnits > BigInt.zero) ...[
                          const SizedBox(height: 4),
                          Text('Change: ${formatUnits(preview!.changeUnits)} $ticker'),
                        ],
                        const SizedBox(height: 6),
                        Text('To: $dest', style: const TextStyle(fontFamily: 'monospace', fontSize: 11)),
                      ],
                    ),
                  ),
                  for (final w in preview!.warnings) SendWarning(w),
                  if (errorText != null) ...[
                    const SizedBox(height: 8),
                    Text(errorText!, style: TextStyle(color: sc.error, fontSize: 13)),
                  ],
                  const SizedBox(height: 14),
                  Row(
                    children: [
                      Expanded(
                        child: OutlinedButton(
                          onPressed: busyNow ? null : () => setSheetState(() => preview = null),
                          child: const Text('Back'),
                        ),
                      ),
                      const SizedBox(width: 10),
                      Expanded(
                        child: FilledButton.icon(
                          onPressed: busyNow
                              ? null
                              : () async {
                                  setSheetState(() {
                                    busyNow = true;
                                    errorText = null;
                                  });
                                  try {
                                    final sent = await onPay(ticker, dest, preview!.amountUnits, dryRun: false);
                                    if (context.mounted) {
                                      // saved either way: it must never look as if it failed, or it would be paid twice
                                      final said = sent.peers == 0
                                          ? 'Payment saved. It will be sent when the $ticker network is reached. Do not send it again.'
                                          : 'Sent $ticker · txid ${sent.txid.substring(0, 12)}…';
                                      ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(said), duration: const Duration(seconds: 6)));
                                    }
                                    if (ctx.mounted) Navigator.pop(ctx);
                                  } on SwapError catch (e) {
                                    if (!ctx.mounted) return;
                                    setSheetState(() {
                                      busyNow = false;
                                      errorText = '$e';
                                    });
                                  }
                                },
                          icon: busyNow
                              ? const SizedBox(
                                  width: 16,
                                  height: 16,
                                  child: CircularProgressIndicator(strokeWidth: 2),
                                )
                              : const Icon(Icons.send_rounded, size: 18),
                          label: Text(preview!.warnings.isEmpty ? 'Confirm & send' : 'Send anyway'),
                        ),
                      ),
                    ],
                  ),
                ],
              ],
            ),
          );
        },
      ),
    ).whenComplete(() {
      addrCtrl.dispose();
      amtCtrl.dispose();
    });
  }

  @override
  Widget build(BuildContext context) {
    final textTheme = Theme.of(context).textTheme;
    return RefreshIndicator(
      onRefresh: onRefresh,
      child: ListView(
      padding: const EdgeInsets.all(16),
      children: [
        Row(
          children: [
            Expanded(child: Text('Wallet', style: textTheme.headlineSmall)),
          ],
        ),
        const SizedBox(height: 4),
        Text(
          'Keys stay encrypted on this device. This phone reads each coin\'s own network for your coins, with no server in between. Payments on their way in show while the Receive screen is open.',
          style: textTheme.bodyMedium?.copyWith(
            color: Theme.of(context).colorScheme.onSurfaceVariant,
          ),
        ),
        if (problem != null) ...[
          const SizedBox(height: 8),
          Text(problem!, style: TextStyle(color: Theme.of(context).colorScheme.error)),
        ],
        const SizedBox(height: 16),
        if (walletWords == null && !walletExists)
          Padding(
            padding: const EdgeInsets.only(bottom: 16),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                FilledButton.icon(
                  onPressed: onCreateWallet,
                  icon: const Icon(Icons.add_circle_outline),
                  label: const Text('Create encrypted wallet'),
                ),
                const SizedBox(height: 8),
                OutlinedButton.icon(
                  onPressed: onRestoreWallet,
                  icon: const Icon(Icons.restore_rounded),
                  label: const Text('Restore from recovery words'),
                ),
              ],
            ),
          )
        else if (walletWords == null && walletExists)
          Padding(
            padding: const EdgeInsets.only(bottom: 16),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                if (biometricsEnabled) ...[
                  FilledButton.icon(
                    onPressed: onUnlockWithBiometrics,
                    icon: const Icon(Icons.fingerprint_rounded),
                    label: const Text('Unlock with biometrics'),
                  ),
                  const SizedBox(height: 8),
                  OutlinedButton.icon(
                    onPressed: onUnlockWallet,
                    icon: const Icon(Icons.password_rounded),
                    label: const Text('Use password'),
                  ),
                ] else
                  FilledButton.icon(
                    onPressed: onUnlockWallet,
                    icon: const Icon(Icons.lock_open_rounded),
                    label: const Text('Unlock wallet'),
                  ),
              ],
            ),
          )
        else
          Card(
            margin: const EdgeInsets.only(bottom: 16),
            child: Padding(
              padding: const EdgeInsets.all(14),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Row(
                    children: [
                      Expanded(
                        child: Text(
                          'Wallet unlocked',
                          style: textTheme.titleSmall,
                        ),
                      ),
                      TextButton.icon(
                        onPressed: onLockWallet,
                        icon: const Icon(Icons.lock_outline, size: 18),
                        label: const Text('Lock'),
                      ),
                    ],
                  ),
                  const SizedBox(height: 4),
                  if (backupConfirmed)
                    Row(
                      children: [
                        Icon(Icons.verified_rounded, size: 18, color: Colors.green.shade700),
                        const SizedBox(width: 6),
                        Text(
                          'Backup confirmed',
                          style: textTheme.bodySmall?.copyWith(color: Colors.green.shade700),
                        ),
                      ],
                    )
                  else
                    Text(
                      'Write down your recovery words and keep them safe. They are the only way to get your coins back.',
                      style: textTheme.bodySmall,
                    ),
                  const SizedBox(height: 8),
                  OutlinedButton.icon(
                    onPressed: onToggleWords,
                    icon: Icon(showWords ? Icons.visibility_off_outlined : Icons.visibility_outlined, size: 18),
                    label: Text(showWords ? 'Hide recovery words' : 'Show recovery words'),
                  ),
                  if (showWords) ...[
                    const SizedBox(height: 8),
                    Builder(
                      builder: (ctx) {
                        final sc = Theme.of(ctx).colorScheme;
                        final list = walletWords!
                            .split(RegExp(r'\s+'))
                            .where((w) => w.isNotEmpty)
                            .toList(growable: false);
                        return Wrap(
                          spacing: 8,
                          runSpacing: 8,
                          children: [
                            for (var i = 0; i < list.length; i++)
                              Container(
                                width: (MediaQuery.of(ctx).size.width - 76) / 2,
                                padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 7),
                                decoration: BoxDecoration(
                                  color: sc.surfaceContainerHighest.withValues(alpha: 0.45),
                                  borderRadius: BorderRadius.circular(8),
                                  border: Border.all(color: sc.outlineVariant.withValues(alpha: 0.6)),
                                ),
                                child: Text(
                                  '${(i + 1).toString().padLeft(2)}. ${list[i]}',
                                  style: const TextStyle(
                                    fontFamily: 'monospace',
                                    fontWeight: FontWeight.w600,
                                    fontSize: 14,
                                    fontFeatures: [FontFeature.tabularFigures()],
                                  ),
                                ),
                              ),
                          ],
                        );
                      },
                    ),
                  ],
                  if (!backupConfirmed) ...[
                    const SizedBox(height: 8),
                    FilledButton.tonalIcon(
                      onPressed: onConfirmBackup,
                      icon: const Icon(Icons.verified_outlined, size: 18),
                      label: const Text('Confirm backup'),
                    ),
                  ],
                  if (biometricsAvailable || biometricsEnabled) ...[
                    const Divider(height: 20),
                    SwitchListTile(
                      contentPadding: EdgeInsets.zero,
                      dense: true,
                      secondary: const Icon(Icons.fingerprint_rounded),
                      title: const Text('Unlock with biometrics'),
                      subtitle: const Text('Protected by Android Keystore'),
                      value: biometricsEnabled,
                      onChanged: onToggleBiometrics,
                    ),
                  ],
                  const Divider(height: 20),
                  Row(
                    children: [
                      const Icon(Icons.timer_outlined, size: 20),
                      const SizedBox(width: 10),
                      const Expanded(child: Text('Auto-lock after leaving app')),
                      DropdownButton<int>(
                        value: autoLockMinutes,
                        underline: const SizedBox.shrink(),
                        items: const [
                          DropdownMenuItem(value: 0, child: Text('Off')),
                          DropdownMenuItem(value: 1, child: Text('1 min')),
                          DropdownMenuItem(value: 5, child: Text('5 min')),
                          DropdownMenuItem(value: 15, child: Text('15 min')),
                        ],
                        onChanged: (v) {
                          if (v != null) onAutoLockChanged(v);
                        },
                      ),
                    ],
                  ),
                  const SizedBox(height: 4),
                  Align(
                    alignment: Alignment.centerLeft,
                    child: TextButton.icon(
                      onPressed: onLookForOlderCoins,
                      icon: const Icon(Icons.manage_search_rounded, size: 18),
                      label: const Text('Look for older coins'),
                    ),
                  ),
                ],
              ),
            ),
          ),
        for (final (ticker, name) in _supportedCoins)
          Card(
            margin: const EdgeInsets.only(bottom: 12),
            child: Padding(
              padding: const EdgeInsets.fromLTRB(12, 8, 12, 12),
              child: Column(
                children: [
                  ListTile(
                    contentPadding: EdgeInsets.zero,
                    leading: _CoinIcon(ticker: ticker, size: 32),
                    title: Text(name, style: const TextStyle(fontWeight: FontWeight.w600)),
                    subtitle: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        if (addresses[ticker]?.isNotEmpty == true)
                          Text(
                            addresses[ticker]!,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: const TextStyle(fontFamily: 'monospace', fontSize: 12),
                          ),
                        Text(
                          _syncLabelFor(ticker),
                          maxLines: 2,
                          style: textTheme.bodySmall?.copyWith(
                            fontSize: 11,
                            color: _syncLabelFor(ticker).endsWith('Synced')
                                ? Colors.green.shade700
                                : Theme.of(context).colorScheme.onSurfaceVariant,
                            fontFeatures: const [FontFeature.tabularFigures()],
                          ),
                        ),
                      ],
                    ),
                    trailing: Column(
                      mainAxisAlignment: MainAxisAlignment.center,
                      crossAxisAlignment: CrossAxisAlignment.end,
                      children: [
                        Text(
                          // until this coin has been looked up, the figure last seen
                          confirmedBalances.containsKey(ticker) || !walletExists
                              ? '${formatUnits(confirmedBalances[ticker] ?? BigInt.zero)} $ticker'
                              : lastBalances[ticker] != null
                                  ? '${formatUnits(lastBalances[ticker]!.$1)} $ticker'
                                  : walletWords == null
                                      ? 'Locked'
                                      : '0 $ticker',
                          style: const TextStyle(
                            fontWeight: FontWeight.w600,
                            fontFeatures: [FontFeature.tabularFigures()],
                          ),
                        ),
                        if (!confirmedBalances.containsKey(ticker) && lastBalances[ticker] != null)
                          Text(
                            _asOf(lastBalances[ticker]!.$2),
                            style: textTheme.bodySmall?.copyWith(fontSize: 11),
                          ),
                        if ((pendingBalances[ticker] ?? BigInt.zero) > BigInt.zero)
                          Text(
                            '+${formatUnits(pendingBalances[ticker]!)} on its way back',
                            style: textTheme.bodySmall?.copyWith(
                              color: Theme.of(context).colorScheme.primary,
                              fontSize: 11,
                              fontFeatures: const [FontFeature.tabularFigures()],
                            ),
                          ),
                      ],
                    ),
                  ),
                  if (confirmedBalances.containsKey(ticker) && claims[ticker] != null) ClaimLines(coin: ticker, claims: claims[ticker]!),
                  if ((notes[ticker] ?? '').isNotEmpty)
                    Text(notes[ticker]!, style: textTheme.bodySmall),
                  const SizedBox(height: 6),
                  Row(
                    children: [
                      Expanded(
                        child: OutlinedButton.icon(
                          onPressed: () => _showReceiveSheet(context, ticker, name),
                          icon: const Icon(Icons.qr_code_2_rounded, size: 18),
                          label: const Text('Receive'),
                        ),
                      ),
                      const SizedBox(width: 10),
                      Expanded(
                        child: FilledButton.tonalIcon(
                          onPressed: () => _showSendSheet(context, ticker, name),
                          icon: const Icon(Icons.send_rounded, size: 18),
                          label: const Text('Send'),
                        ),
                      ),
                    ],
                  ),
                ],
              ),
            ),
          ),
        if (walletExists) ...[
          const SizedBox(height: 8),
          Text('Recent transactions', style: textTheme.titleMedium),
          const SizedBox(height: 8),
          if (txHistory.isEmpty)
            Card(
              child: ListTile(
                leading: const Icon(Icons.history_rounded),
                title: const Text('No transactions to show yet'),
                subtitle: Text(walletWords == null && confirmedBalances.isEmpty
                    ? 'Unlock the wallet once. After that they are shown without unlocking.'
                    : 'Sends and receives appear here once this phone has read the chain.'),
              ),
            )
          else
            for (final tx in txHistory)
              Card(
                margin: const EdgeInsets.only(bottom: 8),
                child: ListTile(
                  leading: _CoinIcon(ticker: tx.coin, size: 28),
                  title: Text(
                    tx.deltaUnits > BigInt.zero
                        ? 'Received ${formatUnits(tx.deltaUnits)} ${tx.coin}'
                        : tx.deltaUnits < BigInt.zero
                            ? 'Sent ${formatUnits(-tx.deltaUnits)} ${tx.coin}'
                            : 'Self-transfer ${tx.coin}',
                    style: TextStyle(
                      fontWeight: FontWeight.w600,
                      color: tx.deltaUnits > BigInt.zero ? Colors.green.shade700 : null,
                      fontFeatures: const [FontFeature.tabularFigures()],
                    ),
                  ),
                  subtitle: Text(
                    '${tx.txid.length > 12 ? tx.txid.substring(0, 12) : tx.txid}… · ${tx.confirmations == 0 ? 'not confirmed yet' : '${tx.confirmations} ${tx.confirmations == 1 ? 'conf' : 'confs'}'}',
                    style: const TextStyle(fontFamily: 'monospace', fontSize: 12),
                  ),
                ),
              ),
        ],
      ],
      ),
    );
  }
}

class _DonutPainter extends CustomPainter {
  const _DonutPainter({required this.segments, required this.trackColor});

  final List<(double fraction, Color color)> segments;
  final Color trackColor;

  @override
  void paint(Canvas canvas, Size size) {
    final center = Offset(size.width / 2, size.height / 2);
    final stroke = 11.0;
    final radius = (size.shortestSide - stroke) / 2;
    final rect = Rect.fromCircle(center: center, radius: radius);

    final trackPaint = Paint()
      ..style = PaintingStyle.stroke
      ..strokeWidth = stroke
      ..color = trackColor;
    canvas.drawCircle(center, radius, trackPaint);

    var start = -1.5707963267948966; // -pi/2 (12 o'clock)
    for (final (fraction, color) in segments) {
      if (fraction <= 0) continue;
      final sweep = fraction * 6.283185307179586; // 2*pi
      final paint = Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = stroke
        ..strokeCap = StrokeCap.butt
        ..color = color;
      canvas.drawArc(rect, start, sweep, false, paint);
      start += sweep;
    }
  }

  @override
  bool shouldRepaint(covariant _DonutPainter oldDelegate) =>
      oldDelegate.segments != segments || oldDelegate.trackColor != trackColor;
}

class _NetworkCard extends StatelessWidget {
  const _NetworkCard({required this.peers, required this.offers});

  final int peers;
  final List<MarketOrder> offers;

  static const _palette = <Color>[
    Color(0xFF2F6FED),
    Color(0xFFE8833A),
    Color(0xFF2FA36B),
    Color(0xFF9B59D0),
    Color(0xFFD6477A),
    Color(0xFFC9A227),
  ];

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final tt = Theme.of(context).textTheme;
    final connected = peers > 0;

    // Group live offers by pair for the donut breakdown.
    final pairCounts = <String, int>{};
    for (final o in offers) {
      pairCounts[o.pair] = (pairCounts[o.pair] ?? 0) + 1;
    }
    final entries = pairCounts.entries.toList()..sort((a, b) => b.value.compareTo(a.value));
    final totalOffers = offers.length;
    final segments = totalOffers > 0
        ? [
            for (var i = 0; i < entries.length; i++)
              (entries[i].value / totalOffers, _palette[i % _palette.length]),
          ]
        : connected
            ? const [(1.0, Color(0xFF2F6FED))]
            : const <(double, Color)>[];

    Widget statTile(String value, String label, {bool wide = false}) {
      return Container(
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 12),
        decoration: BoxDecoration(
          color: scheme.surfaceContainerHighest.withValues(alpha: 0.45),
          borderRadius: BorderRadius.circular(10),
          border: Border.all(color: scheme.outlineVariant.withValues(alpha: 0.6)),
        ),
        child: wide
            ? Row(
                crossAxisAlignment: CrossAxisAlignment.baseline,
                textBaseline: TextBaseline.alphabetic,
                children: [
                  Text(
                    value,
                    style: tt.headlineSmall?.copyWith(
                      fontWeight: FontWeight.w700,
                      fontFeatures: const [FontFeature.tabularFigures()],
                    ),
                  ),
                  const SizedBox(width: 10),
                  Text(label, style: tt.bodyMedium?.copyWith(color: scheme.onSurfaceVariant)),
                ],
              )
            : Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    value,
                    style: tt.titleLarge?.copyWith(
                      fontWeight: FontWeight.w700,
                      fontFeatures: const [FontFeature.tabularFigures()],
                    ),
                  ),
                  const SizedBox(height: 2),
                  Text(label, style: tt.bodySmall?.copyWith(color: scheme.onSurfaceVariant)),
                ],
              ),
      );
    }

    return Card(
      margin: const EdgeInsets.only(bottom: 16),
      child: Padding(
        padding: const EdgeInsets.all(16),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text('The network', style: tt.titleMedium?.copyWith(fontWeight: FontWeight.w700)),
            const SizedBox(height: 12),
            // Unified donut + legend panel (mirrors desktop network card).
            Container(
              padding: const EdgeInsets.all(14),
              decoration: BoxDecoration(
                color: scheme.surfaceContainerHighest.withValues(alpha: 0.45),
                borderRadius: BorderRadius.circular(10),
                border: Border.all(color: scheme.outlineVariant.withValues(alpha: 0.6)),
              ),
              child: Row(
                children: [
                  SizedBox(
                    width: 84,
                    height: 84,
                    child: Stack(
                      alignment: Alignment.center,
                      children: [
                        CustomPaint(
                          size: const Size(84, 84),
                          painter: _DonutPainter(
                            segments: segments,
                            trackColor: scheme.outlineVariant,
                          ),
                        ),
                        Text(
                          connected ? '$totalOffers' : '—',
                          style: tt.titleLarge?.copyWith(
                            fontWeight: FontWeight.w700,
                            fontFeatures: const [FontFeature.tabularFigures()],
                          ),
                        ),
                      ],
                    ),
                  ),
                  const SizedBox(width: 16),
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text(
                          connected
                              ? 'Open offers by pair ($peers dexd ${peers == 1 ? 'peer' : 'peers'})'
                              : 'Connecting to the dexd network',
                          style: tt.titleSmall?.copyWith(fontWeight: FontWeight.w600),
                        ),
                        const SizedBox(height: 6),
                        if (!connected)
                          Text(
                            'Offers appear once another dexd is reached.',
                            style: tt.bodySmall?.copyWith(color: scheme.onSurfaceVariant),
                          )
                        else if (entries.isEmpty)
                          Text(
                            'No live offers reported yet.',
                            style: tt.bodySmall?.copyWith(color: scheme.onSurfaceVariant),
                          )
                        else
                          for (var i = 0; i < entries.length; i++)
                            Padding(
                              padding: const EdgeInsets.only(bottom: 4),
                              child: Row(
                                children: [
                                  Container(
                                    width: 10,
                                    height: 10,
                                    decoration: BoxDecoration(
                                      color: _palette[i % _palette.length],
                                      borderRadius: BorderRadius.circular(3),
                                    ),
                                  ),
                                  const SizedBox(width: 8),
                                  Expanded(
                                    child: Text(
                                      entries[i].key,
                                      style: tt.bodySmall?.copyWith(fontWeight: FontWeight.w600),
                                    ),
                                  ),
                                  Text(
                                    '${entries[i].value} (${((entries[i].value / totalOffers) * 100).round()}%)',
                                    style: tt.bodySmall?.copyWith(
                                      color: scheme.onSurfaceVariant,
                                      fontFeatures: const [FontFeature.tabularFigures()],
                                    ),
                                  ),
                                ],
                              ),
                            ),
                      ],
                    ),
                  ),
                ],
              ),
            ),
            const SizedBox(height: 10),
            // 2-column stat grid with wide top tile (no orphaned cell on mobile).
            statTile(
              connected ? '$totalOffers' : '—',
              totalOffers == 1 ? 'offer open' : 'offers open',
              wide: true,
            ),
            const SizedBox(height: 8),
            Row(
              children: [
                Expanded(
                  child: statTile(
                    connected ? '${entries.length}' : '—',
                    entries.length == 1 ? 'pair active' : 'pairs active',
                  ),
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: statTile(
                    '$peers',
                    peers == 1 ? 'dexd connected' : 'dexds connected',
                  ),
                ),
              ],
            ),
          ],
        ),
      ),
    );
  }
}

typedef _Heard = ({bool listening, List<BigInt> amounts});

/// On the Receive screen: listens to the coin's network while it is open, and says when a payment is seen.
class _AwaitPayment extends StatefulWidget {
  const _AwaitPayment({required this.ticker, required this.onListen});

  final String ticker;
  final Future<_Heard> Function(String ticker, bool on) onListen;

  @override
  State<_AwaitPayment> createState() => _AwaitPaymentState();
}

class _AwaitPaymentState extends State<_AwaitPayment> {
  Timer? _timer;
  Future<void>? _asking;
  _Heard _heard = (listening: false, amounts: const <BigInt>[]);

  @override
  void initState() {
    super.initState();
    _ask();
    _timer = Timer.periodic(const Duration(seconds: 2), (_) => _ask());
  }

  void _ask() {
    final state = WidgetsBinding.instance.lifecycleState;
    if (_asking != null || (state != null && state != AppLifecycleState.resumed)) return;
    _asking = widget.onListen(widget.ticker, true).then((heard) {
      _asking = null;
      if (mounted) setState(() => _heard = heard);
    });
  }

  @override
  void dispose() {
    _timer?.cancel();
    // after any request still running, so that it cannot start the listening again
    final off = widget.onListen;
    final ticker = widget.ticker;
    (_asking ?? Future<void>.value()).whenComplete(() => off(ticker, false));
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final style = Theme.of(context).textTheme.bodySmall;
    return Padding(
      padding: const EdgeInsets.only(top: 14),
      child: Column(
        children: [
          for (final amount in _heard.amounts)
            Text(
              'Payment on its way: ${formatUnits(amount)} ${widget.ticker}, not confirmed yet.',
              textAlign: TextAlign.center,
              style: TextStyle(fontWeight: FontWeight.w600, color: Colors.green.shade700),
            ),
          Text(
            _heard.listening
                ? 'Watching for your payment while this screen is open.'
                : 'Connecting to the ${widget.ticker} network to watch for your payment…',
            textAlign: TextAlign.center,
            style: style,
          ),
        ],
      ),
    );
  }
}

class _SettingsTab extends StatelessWidget {
  const _SettingsTab({required this.onPeople});

  final VoidCallback onPeople;

  static final String _core = DexRustCore.tryOpen()?.coreVersion() ?? 'not available on this device';

  @override
  Widget build(BuildContext context) {
    final textTheme = Theme.of(context).textTheme;
    return ListView(
      padding: const EdgeInsets.all(16),
      children: [
        Text('Settings', style: textTheme.headlineSmall),
        const SizedBox(height: 4),
        Text(
          'This app runs its own dexd. It keeps your keys, checks the chains and finds other people by itself, so there is nothing to connect it to.',
          style: textTheme.bodyMedium?.copyWith(color: Theme.of(context).colorScheme.onSurfaceVariant),
        ),
        const SizedBox(height: 16),
        Card(
          child: ListTile(
            leading: const Icon(Icons.people_outline_rounded),
            title: const Text('People'),
            subtitle: const Text('Your code, the people you know, and a backup of your ID'),
            trailing: const Icon(Icons.chevron_right_rounded),
            onTap: onPeople,
          ),
        ),
        const SizedBox(height: 8),
        Card(
          child: Column(
            children: [
              const ListTile(
                leading: Icon(Icons.info_outline_rounded),
                title: Text('App version'),
                subtitle: Text('$appVersion (build $appBuild)'),
              ),
              const ListTile(
                leading: Icon(Icons.commit_rounded),
                title: Text('Made from'),
                subtitle: Text(appCommit),
              ),
              ListTile(
                leading: const Icon(Icons.memory_rounded),
                title: const Text('dexd inside'),
                subtitle: Text(_core),
              ),
            ],
          ),
        ),
      ],
    );
  }
}
