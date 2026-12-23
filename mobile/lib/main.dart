import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'src/gateway_client.dart';
import 'src/history.dart';
import 'src/rate.dart';
import 'src/rust_bridge.dart';
import 'src/swaps.dart';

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

/// Change addresses watched per coin. Payments from this app use the first one.
const _changeAddressCount = 20;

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

/// Non-custodial Flutter client for dexd (`docs/spec/08-mobile-gateway.md`).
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

typedef _Checked = ({List<GatewayUtxo> checked, List<GatewayUtxo> unchecked, int waiting, String note});

/// Seconds between blocks, to turn the height of a coin into a rough date.
const _blockSeconds = {'BTC': 600, 'LTC': 150, 'RDD': 60, 'DIVI': 60};

/// Unused receive addresses watched beyond the newest one given out.
const _receiveLookahead = 20;

class _HomeShell extends StatefulWidget {
  const _HomeShell();

  @override
  State<_HomeShell> createState() => _HomeShellState();
}

class _HomeShellState extends State<_HomeShell> with WidgetsBindingObserver {
  int _tab = 0;
  GatewayInfo? _gatewayInfo;
  Map<String, ChainTip?> _tips = const {};
  /// Offers heard straight from other dexd users, and how many of them this phone is connected to.
  List<MarketOrder> _offers = const [];
  int _dexPeers = 0;
  /// Why there are none, as the core reports it.
  String? _peersProblem;
  Timer? _peersTimer;
  bool _askingPeers = false;
  /// Swaps this phone has run, newest first, as its own engine reports them.
  final _swaps = ValueNotifier<List<Swap>>(const []);
  String _lastHeard = '';
  String? _walletPath;
  String? _settingsPath;
  String _gatewayUrl = 'http://127.0.0.1:7660';
  String _webhookUrl = '';
  String _gatewayPin = '';
  bool _singleHomeGateway = false;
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
  /// Where no date was given: for each coin, one taken from the oldest coin the gateway reported.
  Map<String, int> _guessedSince = {};
  String? _walletWords;
  /// Scripts of the receive and change addresses per coin, derived once per unlock.
  final Map<String, (List<String>, List<String>)> _scripts = {};
  /// Per coin, what could not be checked and why.
  Map<String, String> _checkNotes = const {};
  /// Per coin still being checked: the coins not checked yet, and how many coins there are in all.
  Map<String, (List<GatewayUtxo>, int)> _waiting = const {};
  Timer? _recheck;
  bool _rechecking = false;
  Timer? _stopChains;
  bool _inBackground = false;
  Map<String, String> _addresses = const {};
  Map<String, BigInt> _confirmedBalances = const {};
  Map<String, BigInt> _pendingBalances = const {};
  /// The last checked balance of each coin and when it was seen (seconds since 1970), to show while the wallet is
  /// locked. Display only: nothing spends from it.
  Map<String, (BigInt, int)> _lastBalances = {};
  String? _lastBalancesPath;
  Map<String, List<GatewayUtxo>> _confirmedUtxos = const {};
  List<GatewayTxHistoryItem> _txHistory = const [];
  /// What this phone read from each chain itself: its transactions, and whether the reading
  /// started early enough for every amount to be right.
  Map<String, OwnHistory> _ownHistory = {};
  /// The gateway's last list of transactions for each coin, kept while it does not answer.
  final Map<String, List<GatewayTxHistoryItem>> _gatewayHistory = {};
  /// Coins whose gateway did not answer last time, and coins this phone has read to the end: without the gateway, only
  /// a finished reading replaces what is shown.
  final Set<String> _noGateway = {};
  final Set<String> _fullyRead = {};
  Map<String, List<GatewayTxHistoryItem>> _sending = {};
  /// Payments seen coming in while a Receive screen was open, not yet in a block. Shown, never counted as money.
  Map<String, List<GatewayTxHistoryItem>> _incoming = {};
  bool _syncingBalances = false;
  Timer? _balanceTimer;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    _initAppState();
    _balanceTimer = Timer.periodic(
      const Duration(seconds: 30),
      (_) {
        unawaited(_refreshBalances());
        unawaited(_retrySent());
      },
    );
    _askPeers();
    _peersTimer = Timer.periodic(const Duration(seconds: 5), (_) => _askPeers());
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _balanceTimer?.cancel();
    _peersTimer?.cancel();
    _recheck?.cancel();
    _stopChains?.cancel();
    _swaps.dispose();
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
      _recheck?.cancel();
      _stopChains?.cancel();
      _stopChains = Timer(const Duration(minutes: 2), chainsStopInBackground);
    } else if (state == AppLifecycleState.resumed) {
      _stopChains?.cancel();
      if (_inBackground) {
        _inBackground = false;
        unawaited(_refreshBalances());
      }
      final pausedAt = _pausedAt;
      _pausedAt = null;
      if (pausedAt != null && _walletWords != null && _autoLockMinutes > 0) {
        if (DateTime.now().difference(pausedAt) >= Duration(minutes: _autoLockMinutes)) {
          _lockWallet();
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
      String savedUrl = _gatewayUrl;
      String savedWebhook = _webhookUrl;
      String savedPin = _gatewayPin;
      bool savedHome = _singleHomeGateway;
      int savedAutoLock = _autoLockMinutes;
      final savedIndexes = <String, int>{};
      int? savedSince;
      bool savedBackup = false;
      final savedGuesses = <String, int>{};
      final settingsFile = File(settingsPath);
      if (await settingsFile.exists()) {
        final raw = await settingsFile.readAsString();
        final map = jsonDecode(raw) as Map<String, dynamic>;
        savedUrl = (map['gateway_url'] as String?)?.trim().isNotEmpty == true
            ? (map['gateway_url'] as String).trim()
            : savedUrl;
        savedWebhook = (map['push_webhook'] as String?) ?? '';
        savedPin = (map['gateway_pin'] as String?) ?? '';
        savedHome = (map['single_home_gateway'] as bool?) ?? false;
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
        _gatewayUrl = savedUrl;
        _webhookUrl = savedWebhook;
        _gatewayPin = savedPin;
        _singleHomeGateway = savedHome;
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
      // Automatically connect to a saved remote gateway on startup so offers & availability appear immediately.
      if (savedUrl.isNotEmpty && savedUrl != 'http://127.0.0.1:7660') {
        final uri = Uri.tryParse(savedUrl);
        if (uri != null && uri.hasScheme && uri.host.isNotEmpty) {
          final client = GatewayClient(endpoint: uri, pin: _gatewayPin);
          try {
            final info = await client.info();
            final tips = <String, ChainTip?>{};
            for (final coin in info.coins) {
              tips[coin] = await client.chainTip(coin);
            }
            if (mounted) {
              _onGatewayUpdated(info, tips);
            }
          } catch (_) {
          } finally {
            client.close();
          }
        }
      }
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
        'gateway_url': _gatewayUrl,
        'push_webhook': _webhookUrl,
        'gateway_pin': _gatewayPin,
        'single_home_gateway': _singleHomeGateway,
        'auto_lock_mins': _autoLockMinutes,
        'address_indexes': _addressIndexes,
        if (_walletSince != null) 'wallet_since': _walletSince,
        'guessed_since': _guessedSince,
        'backup_confirmed': _backupConfirmed,
      }));
    } catch (_) {}
  }

  Future<void> _saveSettings({
    required String gatewayUrl,
    required String webhookUrl,
    required String gatewayPin,
    required bool singleHomeGateway,
  }) async {
    setState(() {
      _gatewayUrl = gatewayUrl;
      _webhookUrl = webhookUrl;
      _gatewayPin = gatewayPin;
      _singleHomeGateway = singleHomeGateway;
    });
    await _persistSettings();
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
      if (swapsOn && _walletPath != null) await _askSwaps();
      final result = await peerOffersInBackground();
      if (!mounted || result == null) return;
      final heard = jsonEncode(result);
      if (heard == _lastHeard) return; // nothing new: leave the screen alone
      _lastHeard = heard;
      setState(() {
        _dexPeers = (result['peers'] as num).toInt();
        _peersProblem = result['problem'] as String?;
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
            ),
        ];
      });
    } finally {
      _askingPeers = false;
    }
  }

  /// The swap engine's state: swaps, and in a build for test coins the balances too (its nodes are not the gateway's).
  Future<void> _askSwaps() async {
    try {
      var state = await callSwaps('app.state') as Map<String, dynamic>;
      final words = _walletWords;
      // the engine starts with its wallet locked, also after a rest in the background
      if (state['unlocked'] != true && words != null) {
        await callSwaps('wallet.use', {'words': words, 'backup_confirmed': _backupConfirmed});
        state = await callSwaps('app.state') as Map<String, dynamic>;
      }
      if (!mounted) return;
      _swaps.value = [for (final s in (state['swaps'] as List).cast<Map<String, dynamic>>()) Swap.fromJson(s)];
      if (_swaps.value.any((s) => !s.finished && !s.waitsForRefund)) unawaited(_keepSwapping());
      if (_walletWords == null) return;
      final balances = (state['balances'] as List).cast<Map<String, dynamic>>();
      setState(() {
        _confirmedBalances = {for (final b in balances) b['coin'] as String: BigInt.from(b['confirmed_units'] as int)};
        _pendingBalances = {for (final b in balances) b['coin'] as String: BigInt.from(b['unconfirmed_units'] as int)};
      });
    } on SwapError catch (e) {
      debugPrint('swaps: $e');
    }
  }

  /// Android's own service keeps a swap going while the screen is off. It ends by itself when there is nothing to do.
  Future<void> _keepSwapping() async {
    try {
      await _appChannel.invokeMethod<bool>('swapServiceStart', {'network': appNetwork, 'test_net': appTestNet});
    } on PlatformException catch (e) {
      debugPrint('swap service: $e');
    } on MissingPluginException {
      // not on Android
    }
  }

  Future<void> _startSwap(String give, String get) async {
    if (_walletWords == null) {
      _say(_walletExists ? 'Unlock your wallet first.' : 'Create a wallet first.');
      setState(() => _tab = 1);
      return;
    }
    if (!_backupConfirmed) {
      _say('Confirm your recovery words first. Without them, a lost phone means lost coins.');
      setState(() => _tab = 1);
      return;
    }
    try {
      await callSwaps('wallet.use', {'words': _walletWords, 'backup_confirmed': true});
    } on SwapError catch (e) {
      _say('$e');
      return;
    }
    if (!mounted) return;
    final started = await reviewSwap(context, give: give, get: get);
    if (started == null || started.isEmpty || !mounted) return;
    _swaps.value = [...started, ..._swaps.value];
    unawaited(_keepSwapping());
    setState(() => _tab = 2);
    openSwap(context, started.first.id, _swaps, formatUnits);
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

  void _onGatewayUpdated(
    GatewayInfo? info,
    Map<String, ChainTip?> tips,
  ) {
    setState(() {
      _gatewayInfo = info;
      _tips = tips;
    });
    if (info != null) {
      unawaited(_refreshBalances());
    }
  }

  Future<void> _refreshBalances({bool rescan = false}) async {
    // a build for test coins takes its balances from the swap engine
    if (_syncingBalances || _inBackground || swapsOn) return;
    final uri = Uri.tryParse(_gatewayUrl.trim());
    final words = _walletWords;
    final core = DexRustCore.tryOpen();
    final canScanWallet = words != null && _addresses.isNotEmpty && core != null;
    if (mounted) {
      setState(() => _syncingBalances = true);
    }
    // the phone reads the chains itself, so it carries on if there is no gateway to ask
    final client = GatewayClient(endpoint: uri ?? Uri(), pin: _gatewayPin);
    var discoveredNew = false;

    // Each coin is fetched alongside the others and shown as soon as it is ready.
    Future<void> refreshCoin(String ticker) async {
      var answering = false;
      try {
        final tip = await client.chainTip(ticker).timeout(const Duration(seconds: 10));
        answering = true;
        if (mounted) setState(() => _tips = {..._tips, ticker: tip});
      } catch (_) {}
      if (!canScanWallet) return;
      final currentIdx = _addressIndexes[ticker] ?? 0;
      final maxIdx = rescan ? currentIdx + 5 : currentIdx;
      // Receive addresses, and the change addresses that payments leave change on.
      var derived = _scripts[ticker];
      if (derived == null || derived.$1.length <= maxIdx + _receiveLookahead) {
        final reply = await walletScriptsInBackground(jsonEncode({
          'words': words,
          'coin': ticker,
          'network': appNetwork,
          'receive': maxIdx + 1 + _receiveLookahead,
          'change': _changeAddressCount,
        }));
        // the wallet may have been locked while this ran
        if (reply == null || _walletWords != words) return;
        derived = (
          (reply['receive'] as List<dynamic>).cast<String>(),
          (reply['change'] as List<dynamic>).cast<String>(),
        );
        _scripts[ticker] = derived;
      }
      final scriptToIdx = <String, int>{
        for (var i = 0; i <= maxIdx; i++) derived.$1[i]: i,
      };
      final scripts = <String>[...scriptToIdx.keys, ...derived.$2];
      if (scripts.isEmpty) return;
      List<GatewayUtxo>? listed;
      if (answering) {
        try {
          listed = await client.chainUtxos(ticker, scripts);
        } catch (_) {
          // Coin may not have an active chain indexer on this gateway yet.
        }
      }
      final utxos = listed ?? <GatewayUtxo>[];
      listed == null ? _noGateway.add(ticker) : _noGateway.remove(ticker);
      var highestUsed = currentIdx;
      for (final u in utxos) {
        final hitIdx = scriptToIdx[u.scriptPubkeyHex];
        if (hitIdx != null && hitIdx > highestUsed) {
          highestUsed = hitIdx;
        }
      }
      // only coins this phone has checked against the block headers can be spent
      final result = await _checkCoins(ticker, utxos, utxos.length);
      if (!mounted || _walletWords != words) return;
      setState(() {
        _showChecked(ticker, utxos, utxos.length, result);
        if (rescan && highestUsed > currentIdx) {
          _addressIndexes = {..._addressIndexes, ticker: highestUsed};
          _addresses = {
            ..._addresses,
            ticker: core.receiveAddress(words: words, coin: ticker, index: highestUsed),
          };
          discoveredNew = true;
        }
      });
      _scheduleRecheck();
      if (listed == null) return;
      try {
        _gatewayHistory[ticker] = await client.chainHistory(ticker, scripts, limit: 25);
      } catch (_) {
        // Older gateways may not expose chain.history yet.
      }
    }

    try {
      await Future.wait([for (final (ticker, _) in _supportedCoins) refreshCoin(ticker)]);
    } finally {
      client.close();
      if (discoveredNew) {
        await _persistSettings();
      }
      if (mounted) {
        setState(() {
          if (canScanWallet && _walletWords == words) {
            _txHistory = mergeHistory([for (final rows in _gatewayHistory.values) ...rows], _ownHistory, [..._sending.values, ..._incoming.values].expand((rows) => rows))
              ..sort((a, b) {
                final tsCmp = b.timestamp.compareTo(a.timestamp);
                if (tsCmp != 0) return tsCmp;
                return b.height.compareTo(a.height);
              });
          }
          _syncingBalances = false;
        });
        // unlocked (or locked) while this ran: do not leave it to the next timer
        if (_walletWords != words) unawaited(_refreshBalances());
      }
    }
  }

  /// Listens (or stops) for a payment to this coin's receive addresses, and adds what is seen to the list.
  Future<_Heard> _listen(String ticker, bool on) async {
    final scripts = _scripts[ticker]?.$1;
    if (scripts == null) return (listening: false, amounts: const <BigInt>[]);
    final reply = await listenInBackground(jsonEncode({'coin': ticker, 'scripts': scripts, 'on': on}));
    final rows = [
      for (final t in (reply?['seen'] as List<dynamic>? ?? const []).cast<Map<String, dynamic>>())
        GatewayTxHistoryItem(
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
        final listed = {for (final t in _txHistory) '${t.coin}:${t.txid}'};
        _txHistory = [...rows.where((t) => !listed.contains('${t.coin}:${t.txid}')), ..._txHistory];
      });
    }
    return (listening: reply?['listening'] == true, amounts: [for (final t in rows) t.deltaUnits]);
  }

  /// Puts the outcome of a check on the screen. Call inside `setState`.
  void _showChecked(String ticker, List<GatewayUtxo> utxos, int total, _Checked result) {
    final waiting = Map.of(_waiting);
    result.waiting > 0 ? waiting[ticker] = (utxos, total) : waiting.remove(ticker);
    _waiting = waiting;
    _checkNotes = {..._checkNotes, ticker: result.note};
    // half a reading with no gateway beside it would show less than there is
    if (_noGateway.contains(ticker) && !_fullyRead.contains(ticker)) return;
    _confirmedUtxos = {..._confirmedUtxos, ticker: result.checked};
    _confirmedBalances = {..._confirmedBalances, ticker: _sum(result.checked)};
    _pendingBalances = {..._pendingBalances, ticker: _sum(result.unchecked)};
    if (result.unchecked.isEmpty && !result.note.startsWith('A payment')) _remember(ticker, _sum(result.checked));
  }

  static BigInt _sum(List<GatewayUtxo> utxos) =>
      utxos.fold(BigInt.zero, (total, u) => total + u.valueUnits);

  /// Checks coins on this phone against the block headers. Nothing is asked of the gateway.
  Future<_Checked>
      _checkCoins(String ticker, List<GatewayUtxo> utxos, int total) async {
    final check = utxos.isEmpty
        ? null
        : await checkCoinsInBackground(jsonEncode({
            'coin': ticker,
            'coins': [for (final u in utxos) u.toCheck()],
          }));
    final passed = <String, Map<String, dynamic>>{
      for (final c in (check?['checked'] as List<dynamic>? ?? const []))
        '${c['txid']}:${c['vout']}': c as Map<String, dynamic>,
    };
    final checked = <GatewayUtxo>[];
    final unchecked = <GatewayUtxo>[];
    for (final u in utxos) {
      final ok = passed['${u.txid}:${u.vout}'];
      if (ok == null) {
        unchecked.add(u);
      } else {
        final value = BigInt.parse(ok['value_units'] as String);
        checked.add(u.checked(value, (ok['confirmations'] as num).toInt()));
      }
    }
    final rejected = (check?['rejected'] as num?)?.toInt() ?? 0;
    final waiting = (check?['waiting'] as num?)?.toInt() ?? (check == null ? utxos.length : 0);
    final tooOld = (check?['too_old'] as num?)?.toInt() ?? 0;
    final noProof = (check?['no_proof'] as num?)?.toInt() ?? 0;
    final note = [
      if (waiting > 0) 'Still checking $waiting of $total coins against the $ticker network.',
      if (rejected > 0) 'Warning: your gateway sent $rejected coin(s) that are not on the $ticker chain. Do not trust it.',
      if (noProof > 0) 'Your gateway has no proof for $noProof coin(s), so they cannot be checked or spent here.',
      if (tooOld > 0) '$tooOld coin(s) are too old for this app to check. Spend them with dexd on a computer.',
    ].join(' ');
    final result = (checked: checked, unchecked: unchecked, waiting: waiting, note: note);
    final found = await _addOwnScan(ticker, utxos, result);
    return _holdSent(ticker, found, listedKnown: !_noGateway.contains(ticker));
  }

  /// Sets what the gateway says beside what this phone read from the chain itself. Once the reading is done, its list
  /// of confirmed coins is the one used.
  Future<_Checked> _addOwnScan(String ticker, List<GatewayUtxo> gateway, _Checked proven) async {
    final scripts = _scripts[ticker];
    final tip = _tips[ticker]?.height;
    if (scripts == null) return proven;
    final answered = !_noGateway.contains(ticker);
    String outpoint(GatewayUtxo u) => '${u.txid}:${u.vout}';
    final now = DateTime.now().millisecondsSinceEpoch ~/ 1000;
    var since = _walletSince ?? _guessedSince[ticker];
    if (since == null) {
      if (!answered || tip == null) {
        _fullyRead.remove(ticker);
        return (
          checked: proven.checked,
          unchecked: proven.unchecked,
          waiting: proven.waiting,
          note: 'Your gateway is not answering, and this phone does not yet know how far back to read the $ticker chain.',
        );
      }
      // from a day before the oldest coin the gateway reports
      final heights = [for (final u in gateway) if (u.height > 0) u.height];
      final back = heights.isEmpty ? 0 : (tip - heights.reduce((a, b) => a < b ? a : b)).clamp(0, tip);
      since = now - back * _blockSeconds[ticker]! - 86400;
      _guessedSince[ticker] = since;
      await _persistSettings();
    }
    final held = {for (final u in proven.checked) outpoint(u): u};
    final scan = await ownCoinsInBackground(jsonEncode({
      'coin': ticker,
      'scripts': [...scripts.$1, ...scripts.$2],
      'since': since,
      'known': held.keys.toList(),
    }));
    final state = scan?['state'] as String? ?? 'starting';
    final guessed = _walletSince == null
        ? ' It reads from the oldest coin your gateway reported, so anything older is not looked for.'
        : '';
    ({String text, int waiting}) status = switch (state) {
      'done' => (text: 'This phone read the $ticker chain itself.$guessed', waiting: 0),
      'unsure' => (text: 'Peers disagree about the $ticker chain, so this phone cannot check your coins now.', waiting: 1),
      _ => (text: 'Reading the $ticker chain for your coins: ${scan?['percent'] ?? 0}%.', waiting: 1),
    };
    String join(String a, String b) => [a, b].where((t) => t.isNotEmpty).join(' ');
    final tipHeight = (scan?['tip_height'] as num?)?.toInt() ?? 0;
    if (!answered && tipHeight > 0) {
      _tips = {..._tips, ticker: ChainTip(height: tipHeight, hash: '', merkleRoot: '', time: (scan!['tip_time'] as num).toInt())};
    }
    if (state != 'done') {
      _fullyRead.remove(ticker);
      return (checked: proven.checked, unchecked: proven.unchecked, waiting: proven.waiting + status.waiting, note: join(proven.note, status.text));
    }
    final fromHeight = (scan!['from_height'] as num).toInt();
    _ownHistory = {
      ..._ownHistory,
      ticker: (
        rows: [
          for (final t in (scan['history'] as List<dynamic>? ?? const []).cast<Map<String, dynamic>>())
            GatewayTxHistoryItem(
              coin: ticker,
              txid: t['txid'] as String,
              height: (t['height'] as num).toInt(),
              confirmations: (t['confirmations'] as num).toInt(),
              deltaUnits: BigInt.parse(t['delta_units'] as String),
              timestamp: (t['time'] as num).toInt(),
            ),
        ],
        whole: _walletSince != null && scan['older_not_read'] != true,
      ),
    };
    final listed = gateway.map(outpoint).toSet();
    // the gateway is asked only about the addresses given out, not the ones watched ahead
    final asked = {...scripts.$1.take((_addressIndexes[ticker] ?? 0) + 1), ...scripts.$2};
    final checked = <GatewayUtxo>[];
    final found = <String>{};
    var fetching = 0;
    var leftOut = 0;
    for (final c in (scan['coins'] as List<dynamic>).cast<Map<String, dynamic>>()) {
      final key = '${c['txid']}:${c['vout']}';
      final value = BigInt.parse(c['value_units'] as String);
      final confirmations = (c['confirmations'] as num).toInt();
      found.add(key);
      // a coin only just mined may not have reached the gateway yet
      if (answered && !listed.contains(key) && confirmations >= 3 && asked.contains(c['script'])) leftOut++;
      final known = held[key];
      final raw = c['tx_raw'] as String;
      if (known != null) {
        checked.add(known.checked(value, confirmations));
      } else if (raw.isNotEmpty) {
        checked.add(GatewayUtxo(
          txid: c['txid'] as String,
          vout: (c['vout'] as num).toInt(),
          valueUnits: value,
          scriptPubkeyHex: c['script'] as String,
          height: (c['height'] as num).toInt(),
          confirmations: confirmations,
          coinbase: c['coinbase'] as bool,
          prevTxRaw: raw,
        ));
      } else {
        fetching++; // its transaction is on the way
      }
    }
    // proven coins from before the reading started stay; later ones the phone did not find have been spent
    var spent = 0;
    for (final u in proven.checked) {
      if (found.contains(outpoint(u))) continue;
      u.height < fromHeight ? checked.add(u) : spent++;
    }
    fetching == 0 ? _fullyRead.add(ticker) : _fullyRead.remove(ticker);
    final note = [
      status.text,
      if (!answered) 'Your gateway is not answering: this is what the phone read for itself.',
      if (leftOut > 0) 'Warning: your gateway left out $leftOut coin(s) that this phone found.',
      if (spent > 0) 'Your gateway listed $spent coin(s) that are already spent.',
      if (scan['older_not_read'] == true) 'Coins older than about two years are not looked for here.',
    ].join(' ');
    return (
      checked: checked,
      unchecked: [for (final u in proven.unchecked) if (!found.contains(outpoint(u))) u],
      waiting: fetching + (proven.unchecked.any((u) => !found.contains(outpoint(u))) ? proven.waiting : 0),
      note: join(note, proven.unchecked.any((u) => !found.contains(outpoint(u))) ? proven.note : ''),
    );
  }

  /// While coins are waiting for headers, looks again every 5 seconds.
  void _scheduleRecheck() {
    _recheck?.cancel();
    if (_waiting.isEmpty || !mounted || _walletWords == null || _inBackground) return;
    _recheck = Timer(const Duration(seconds: 5), _recheckCoins);
  }

  Future<void> _recheckCoins() async {
    if (_rechecking || _inBackground) return;
    _rechecking = true;
    try {
      for (final MapEntry(key: ticker, value: entry) in _waiting.entries.toList()) {
        final result = await _checkCoins(ticker, entry.$1, entry.$2);
        // locked, or replaced by a newer list from the gateway, while this ran
        if (!mounted || _waiting[ticker]?.$1 != entry.$1) continue;
        // nothing new: leave the screen alone
        if (result.checked.length == (_confirmedUtxos[ticker]?.length ?? 0) && result.note == _checkNotes[ticker]) continue;
        setState(() => _showChecked(ticker, entry.$1, entry.$2, result));
      }
    } finally {
      _rechecking = false;
      _scheduleRecheck();
    }
  }

  Future<void> _newReceiveAddress(String ticker) async {
    final words = _walletWords;
    final core = DexRustCore.tryOpen();
    if (words == null || core == null) return;
    final nextIdx = (_addressIndexes[ticker] ?? 0) + 1;
    final addr = core.receiveAddress(words: words, coin: ticker, index: nextIdx);
    if (addr.isEmpty) return;
    setState(() {
      _addressIndexes = {..._addressIndexes, ticker: nextIdx};
      _addresses = {..._addresses, ticker: addr};
    });
    await _persistSettings();
    unawaited(_refreshBalances());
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
    unawaited(_refreshBalances());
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

  void _lockWallet() {
    unawaited(_saveLastBalances()); // with the latest times
    if (swapsOn) unawaited(_lockEngine());
    setState(() {
      _walletWords = null;
      _showWords = false;
      _scripts.clear();
      _checkNotes = const {};
      _waiting = const {};
      _recheck?.cancel();
      _addresses = const {};
      _confirmedBalances = const {};
      _pendingBalances = const {};
      _confirmedUtxos = const {};
      _txHistory = const [];
      _ownHistory = {};
      _gatewayHistory.clear();
      _fullyRead.clear();
      _sending = {};
      _incoming = {};
    });
  }

  /// Sends a signed payment straight to the coin's network. It is saved first, and sent again until it is confirmed.
  Future<String> _broadcastTx(String coin, String txRawHex) async {
    final reply = await sendInBackground(jsonEncode({'coin': coin, 'tx_raw': txRawHex}));
    if (reply == null) throw StateError('The payment could not be sent.');
    final error = reply['error'] as String?;
    if (error != null) throw StateError(error);
    // at once, so the same coins are not offered again before the next refresh
    final held = await _holdSent(coin, (checked: _confirmedUtxos[coin] ?? const [], unchecked: const [], waiting: 0, note: ''), listedKnown: false);
    if (mounted) {
      setState(() {
        _checkNotes = {..._checkNotes, coin: held.note};
        _confirmedUtxos = {..._confirmedUtxos, coin: held.checked};
        _confirmedBalances = {..._confirmedBalances, coin: _sum(held.checked)};
      });
    }
    unawaited(_refreshBalances());
    // saved either way: it must never look as if it failed, or it would be paid twice
    return (reply['peers'] as num).toInt() == 0
        ? 'Payment saved. It will be sent when the $coin network is reached. Do not send it again.'
        : 'Sent $coin · txid ${(reply['txid'] as String).substring(0, 12)}…';
  }

  /// Tries again any payment still waiting, also while the wallet is locked.
  Future<void> _retrySent() async {
    if (_inBackground || _walletWords != null) return; // unlocked: the balance refresh does it
    for (final (ticker, _) in _supportedCoins) {
      await sentInBackground(jsonEncode({'coin': ticker, 'own_scripts': <String>[]}));
    }
  }

  /// Takes out the coins that payments still waiting have spent, and says what is on its way.
  Future<_Checked> _holdSent(String ticker, _Checked found, {required bool listedKnown}) async {
    final scripts = _scripts[ticker];
    if (scripts == null) return found;
    String outpoint(GatewayUtxo u) => '${u.txid}:${u.vout}';
    final state = await sentInBackground(jsonEncode({
      'coin': ticker,
      'own_scripts': [...scripts.$1, ...scripts.$2],
      // without a full list, a coin not being there says nothing
      'listed': listedKnown ? [...found.checked, ...found.unchecked].map(outpoint).toList() : null,
    }));
    final waiting = (state?['waiting'] as num?)?.toInt() ?? 0;
    _sending = {
      ..._sending,
      ticker: [
        for (final p in (state?['payments'] as List<dynamic>? ?? const []).cast<Map<String, dynamic>>())
          GatewayTxHistoryItem(
            coin: ticker,
            txid: p['txid'] as String,
            height: 0,
            confirmations: 0,
            deltaUnits: -BigInt.parse(p['paid_units'] as String),
            timestamp: (p['sent_at'] as num).toInt(),
          ),
      ],
    };
    if (waiting == 0) return found;
    final spent = (state!['spent'] as List<dynamic>).cast<String>().toSet();
    final change = BigInt.parse(state['change_units'] as String);
    final note = [
      (state['undelivered'] as num).toInt() > 0
          ? 'A payment is saved and waiting to reach the $ticker network.'
          : 'A payment is waiting to be confirmed.',
      if (change > BigInt.zero) '${formatUnits(change)} $ticker comes back to you when it is.',
      found.note,
    ].where((t) => t.isNotEmpty).join(' ');
    return (
      checked: found.checked.where((u) => !spent.contains(outpoint(u))).toList(),
      unchecked: found.unchecked.where((u) => !spent.contains(outpoint(u))).toList(),
      // confirmation is picked up by the regular refresh
      waiting: found.waiting,
      note: note,
    );
  }

  @override
  Widget build(BuildContext context) {
    final pages = <Widget>[
      _SwapTab(
        networkConnected: _dexPeers > 0,
        offers: _offers,
        balances: _confirmedBalances,
        checking: _waiting.keys.toSet(),
        locked: _walletExists && _walletWords == null,
        lastBalances: _lastBalances,
        onOpenWallet: () => setState(() => _tab = 1),
        onSwap: _startSwap,
        onTestCoins: _getTestCoins,
      ),
      _WalletTab(
        gatewayInfo: _gatewayInfo,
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
        lastBalances: _lastBalances,
        checkNotes: _checkNotes,
        checking: {
          ..._waiting.keys,
          // not fetched since unlocking
          if (_walletWords != null)
            for (final (ticker, _) in _supportedCoins)
              if (!_confirmedBalances.containsKey(ticker)) ticker,
        },
        confirmedUtxos: _confirmedUtxos,
        txHistory: _txHistory,
        syncingBalances: _syncingBalances,
        onRefreshBalances: () => _refreshBalances(rescan: false),
        onRescanBalances: () => _refreshBalances(rescan: true),
        onNewAddress: _newReceiveAddress,
        onBroadcastTx: _broadcastTx,
        onListen: _listen,
        onAutoLockChanged: _setAutoLockMinutes,
        onCreateWallet: _createWallet,
        onRestoreWallet: _restoreWallet,
        onConfirmBackup: _confirmBackup,
        onUnlockWallet: _unlockWallet,
        onUnlockWithBiometrics: _unlockWithBiometrics,
        onToggleBiometrics: _setBiometricsEnabled,
        onLockWallet: _lockWallet,
      ),
      _ActivityTab(gatewayInfo: _gatewayInfo, peers: _dexPeers, problem: _peersProblem, offers: _offers, swaps: _swaps),
      _SettingsTab(
        initialUrl: _gatewayUrl,
        initialWebhook: _webhookUrl,
        initialPin: _gatewayPin,
        initialSingleHomeGateway: _singleHomeGateway,
        initialConnected: _gatewayInfo != null,
        onSaveSettings: _saveSettings,
        onConnected: _onGatewayUpdated,
      ),
    ];
    final connected = swapsOn ? _dexPeers > 0 : _gatewayInfo != null;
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
            const Text(swapsOn ? 'Test coins' : 'dexd mobile', style: TextStyle(fontWeight: FontWeight.w700)),
          ],
        ),
        actions: [
          Padding(
            padding: const EdgeInsets.only(right: 12),
            child: InkWell(
              borderRadius: BorderRadius.circular(999),
              onTap: () => setState(() => _tab = 3),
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
          _showWords = false;
        }),
        destinations: const [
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
            icon: Icon(Icons.receipt_long_outlined),
            selectedIcon: Icon(Icons.receipt_long),
            label: 'Activity',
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

enum _SwapMode { now, offer }

/// Inside the app a txid is in the byte order of the wire; people and block explorers write it the other way round.
String _shownTxid(String wire) => [for (var i = wire.length - 2; i >= 0; i -= 2) wire.substring(i, i + 2)].join();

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
    required this.networkConnected,
    required this.offers,
    required this.balances,
    required this.checking,
    required this.locked,
    required this.lastBalances,
    required this.onOpenWallet,
    required this.onSwap,
    required this.onTestCoins,
  });

  final bool networkConnected;
  final List<MarketOrder> offers;
  final Map<String, BigInt> balances;
  final Set<String> checking;
  final bool locked;
  final Map<String, (BigInt, int)> lastBalances;
  final VoidCallback onOpenWallet;
  final Future<void> Function(String give, String get) onSwap;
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

  @override
  void initState() {
    super.initState();
    // the suggestion follows what is typed
    _fromAmount.addListener(_limitSend);
    _fromAmount.addListener(_retype);
    _toAmount.addListener(_retype);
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
      if (mounted) _limitSend();
    });
  }

  void _retype() {
    if (_mode == _SwapMode.offer) setState(() {});
  }

  /// Under "You get" when setting a rate: an amount to start from, and a warning when what is typed is far from it.
  Widget _suggestion(TextStyle? style, TextStyle? link) {
    final rate = suggestedRate(widget.offers, _fromCoin, _toCoin);
    if (rate == null) {
      return Text('Nobody has offered on these coins yet, so there is nothing to suggest. Check a price on an exchange first.', style: style);
    }
    final send = parseAmount(_fromAmount.text);
    if (send == null) return Text('Enter what you send to see a suggested amount.', style: style);
    final suggested = tidyAmount(rate.amountFor(send));
    if (suggested <= BigInt.zero) return const SizedBox.shrink();
    final typed = parseAmount(_toAmount.text);
    final percent = typed == null ? BigInt.zero : (typed - suggested).abs() * BigInt.from(100) ~/ suggested;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Wrap(
          crossAxisAlignment: WrapCrossAlignment.center,
          spacing: 6,
          children: [
            Text('Suggested: ${formatUnits(suggested)} $_toCoin', style: style),
            if (typed != suggested)
              InkWell(
                onTap: () => _toAmount.text = formatUnits(suggested),
                child: Padding(padding: const EdgeInsets.symmetric(vertical: 4, horizontal: 2), child: Text('Use this', style: link)),
              ),
          ],
        ),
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

  @override
  void dispose() {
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
      _toAmount.text = oldFromText;
    });
    _limitSend();
  }

  void _selectFrom(String coin) {
    setState(() {
      if (coin == _toCoin) {
        _toCoin = _fromCoin;
      }
      _fromCoin = coin;
    });
    _limitSend();
  }

  void _selectTo(String coin) {
    setState(() {
      if (coin == _fromCoin) {
        _fromCoin = _toCoin;
      }
      _toCoin = coin;
    });
    _limitSend();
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
    if (swapsOn && !isOffer) {
      if (parseAmount(sendText) == null) {
        ScaffoldMessenger.of(context).showSnackBar(const SnackBar(content: Text('Enter an amount greater than zero.')));
        return;
      }
      FocusScope.of(context).unfocus();
      unawaited(widget.onSwap('$sendText $_fromCoin', _toCoin));
      return;
    }
    final getText = _toAmount.text.trim();
    if (isOffer && getText.isEmpty) {
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text('Enter how much $_toCoin you want to receive.')),
      );
      return;
    }
    showModalBottomSheet<void>(
      context: context,
      showDragHandle: true,
      builder: (ctx) {
        final tt = Theme.of(ctx).textTheme;
        final sc = Theme.of(ctx).colorScheme;
        return Padding(
          padding: const EdgeInsets.fromLTRB(20, 4, 20, 24),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Text(isOffer ? 'Review offer' : 'Review swap', style: tt.titleLarge),
              const SizedBox(height: 12),
              Card(
                child: Padding(
                  padding: const EdgeInsets.all(14),
                  child: Column(
                    children: [
                      Row(
                        mainAxisAlignment: MainAxisAlignment.spaceBetween,
                        children: [
                          Text('You send', style: tt.bodyMedium?.copyWith(color: sc.onSurfaceVariant)),
                          Text('$sendText $_fromCoin', style: tt.titleMedium?.copyWith(fontWeight: FontWeight.w700)),
                        ],
                      ),
                      const Divider(height: 20),
                      Row(
                        mainAxisAlignment: MainAxisAlignment.spaceBetween,
                        children: [
                          Text('You get', style: tt.bodyMedium?.copyWith(color: sc.onSurfaceVariant)),
                          Text(
                            getText.isEmpty ? 'Best available $_toCoin' : '$getText $_toCoin',
                            style: tt.titleMedium?.copyWith(fontWeight: FontWeight.w700),
                          ),
                        ],
                      ),
                    ],
                  ),
                ),
              ),
              const SizedBox(height: 10),
              Row(
                children: [
                  const Icon(Icons.shield_outlined, size: 18),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text(
                      'Swaps are not available in this app yet',
                      style: tt.bodySmall?.copyWith(color: sc.onSurfaceVariant),
                    ),
                  ),
                ],
              ),
              const SizedBox(height: 16),
              FilledButton(
                onPressed: () {
                  Navigator.pop(ctx);
                  ScaffoldMessenger.of(context).showSnackBar(
                    SnackBar(
                      content: const Text('Swaps are not available in this app yet.'),
                    ),
                  );
                },
                style: FilledButton.styleFrom(minimumSize: const Size.fromHeight(48)),
                child: Text(isOffer ? 'Publish offer' : 'Start swap'),
              ),
            ],
          ),
        );
      },
    );
  }

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final textTheme = Theme.of(context).textTheme;

    // Offers where the maker gives `_toCoin` in exchange for `_fromCoin` (exact BigInt sum).
    final matching = widget.offers
        .where((o) => o.giveCoin == _toCoin && o.getCoin == _fromCoin)
        .toList(growable: false);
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
                last == null ? 'Wallet locked' : 'Wallet locked · ${formatUnits(last.$1)} $_fromCoin ${_asOf(last.$2)}',
                style: smallStyle,
              ),
              InkWell(onTap: widget.onOpenWallet, child: Text('Unlock', style: linkStyle)),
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
        if (swapsOn && (_fromCoin == 'LTC' || _fromCoin == 'BTC') && fromBalance == BigInt.zero)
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
            : Wrap(
                    crossAxisAlignment: WrapCrossAlignment.center,
                    spacing: 4,
                    children: [
                      Text('No offers for $_fromCoin → $_toCoin right now.', style: smallStyle),
                      InkWell(
                        onTap: () => setState(() => _mode = _SwapMode.offer),
                        child: Text('Set my rate', style: linkStyle),
                      ),
                      Text(
                        '— your coins stay in your wallet until someone takes it.',
                        style: smallStyle,
                      ),
                    ],
                  );

    return ListView(
      padding: const EdgeInsets.all(16),
      children: [
        SegmentedButton<_SwapMode>(
          segments: const [
            ButtonSegment(value: _SwapMode.now, label: Text('Swap now')),
            ButtonSegment(value: _SwapMode.offer, label: Text('Set my rate')),
          ],
          selected: {_mode},
          onSelectionChanged: (sel) => setState(() => _mode = sel.first),
        ),
        const SizedBox(height: 16),
        Stack(
          alignment: Alignment.center,
          children: [
            Column(
              children: [
                _CoinAmountCard(
                  label: 'You send',
                  meta: fromMetaWidget,
                  coin: _fromCoin,
                  controller: _fromAmount,
                  hint: '0.0',
                  onCoinChanged: _selectFrom,
                ),
                const SizedBox(height: 20),
                _CoinAmountCard(
                  label: 'You get',
                  meta: _mode == _SwapMode.now
                      ? toMetaWidget
                      : Column(
                          crossAxisAlignment: CrossAxisAlignment.start,
                          children: [
                            if (matching.isNotEmpty || !widget.networkConnected) toMetaWidget,
                            _suggestion(smallStyle, linkStyle),
                          ],
                        ),
                  coin: _toCoin,
                  controller: _toAmount,
                  hint: _mode == _SwapMode.now ? 'Quoted automatically' : '0.0',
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
        FilledButton(
          onPressed: _onPrimaryAction,
          style: FilledButton.styleFrom(minimumSize: const Size.fromHeight(48)),
          child: Text(_mode == _SwapMode.now ? 'Review swap' : 'Create offer'),
        ),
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
  });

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
    required this.gatewayInfo,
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
    required this.lastBalances,
    required this.checkNotes,
    required this.checking,
    required this.confirmedUtxos,
    required this.txHistory,
    required this.syncingBalances,
    required this.onRefreshBalances,
    required this.onRescanBalances,
    required this.onNewAddress,
    required this.onBroadcastTx,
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

  final GatewayInfo? gatewayInfo;
  final Map<String, ChainTip?> tips;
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
  final Map<String, String> checkNotes;
  final Map<String, (BigInt, int)> lastBalances;
  final Set<String> checking;
  final Map<String, List<GatewayUtxo>> confirmedUtxos;
  final List<GatewayTxHistoryItem> txHistory;
  final bool syncingBalances;
  final Future<void> Function() onRefreshBalances;
  final Future<void> Function() onRescanBalances;
  final Future<void> Function(String ticker) onNewAddress;
  final Future<String> Function(String coin, String txRawHex) onBroadcastTx;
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
    if (tip == null) {
      // without a gateway the block number comes from the phone's own reading, which needs the wallet open
      return gatewayInfo == null && walletWords == null ? 'Unlock to check for new payments' : 'Syncing…';
    }
    final block = 'Block ${_thousands(tip.height)}';
    if (checking.contains(ticker)) return '$block · Syncing…';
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
                      if (context.mounted) {
                        ScaffoldMessenger.of(context).showSnackBar(
                          SnackBar(content: Text('Generated new $ticker receive address.')),
                        );
                      }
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
    SignedPayment? preview;
    bool broadcasting = false;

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
                      helperText: 'Available: ${formatUnits(confirmedBalances[ticker] ?? BigInt.zero)} $ticker',
                      border: const OutlineInputBorder(),
                    ),
                  ),
                  if (errorText != null) ...[
                    const SizedBox(height: 8),
                    Text(errorText!, style: TextStyle(color: sc.error, fontSize: 13)),
                  ],
                  const SizedBox(height: 14),
                  FilledButton.icon(
                    onPressed: () {
                      final dest = addrCtrl.text.trim();
                      final amtUnits = parseAmount(amtCtrl.text);
                      if (dest.isEmpty || amtUnits == null) {
                        setSheetState(() => errorText = 'Enter a valid destination address and amount.');
                        return;
                      }
                      final core = DexRustCore.tryOpen();
                      if (core == null) {
                        setSheetState(() => errorText = 'Rust wallet core is only loaded on Android.');
                        return;
                      }
                      if (!core.validateAddress(coin: ticker, address: dest)) {
                        setSheetState(() => errorText = 'That is not a valid $ticker mainnet address.');
                        return;
                      }
                      final utxos = (confirmedUtxos[ticker] ?? const <GatewayUtxo>[])
                          .map((u) => {
                                'txid': u.txid,
                                'vout': u.vout,
                                'prev_tx_raw': u.prevTxRaw,
                              })
                          .toList(growable: false);
                      if (utxos.isEmpty) {
                        setSheetState(() => errorText = 'No confirmed $ticker outputs available to spend yet.');
                        return;
                      }
                      final (signed, err) = core.buildSignedPayment(
                        words: walletWords!,
                        coin: ticker,
                        toAddress: dest,
                        amountUnits: amtUnits,
                        utxos: utxos,
                        maxReceiveIndex: (addressIndexes[ticker] ?? 0) + _receiveLookahead,
                        maxChangeIndex: _changeAddressCount - 1,
                      );
                      if (signed == null) {
                        setSheetState(() => errorText = err ?? 'Could not build transaction.');
                        return;
                      }
                      setSheetState(() {
                        errorText = null;
                        preview = signed;
                      });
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
                        Text('Network fee: ${formatUnits(preview!.feeUnits)} $ticker (${preview!.vsize} vB)'),
                        if (preview!.changeUnits > BigInt.zero) ...[
                          const SizedBox(height: 4),
                          Text('Change: ${formatUnits(preview!.changeUnits)} $ticker'),
                        ],
                        const SizedBox(height: 6),
                        Text(
                          'txid: ${_shownTxid(preview!.txid)}',
                          style: const TextStyle(fontFamily: 'monospace', fontSize: 11),
                          maxLines: 2,
                          overflow: TextOverflow.ellipsis,
                        ),
                      ],
                    ),
                  ),
                  if (errorText != null) ...[
                    const SizedBox(height: 8),
                    Text(errorText!, style: TextStyle(color: sc.error, fontSize: 13)),
                  ],
                  const SizedBox(height: 14),
                  Row(
                    children: [
                      Expanded(
                        child: OutlinedButton(
                          onPressed: broadcasting ? null : () => setSheetState(() => preview = null),
                          child: const Text('Back'),
                        ),
                      ),
                      const SizedBox(width: 10),
                      Expanded(
                        child: FilledButton.icon(
                          onPressed: broadcasting
                              ? null
                              : () async {
                                  setSheetState(() {
                                    broadcasting = true;
                                    errorText = null;
                                  });
                                  try {
                                    final txid = await onBroadcastTx(ticker, preview!.txRaw); // what to tell the user
                                    if (!ctx.mounted) return;
                                    Navigator.pop(ctx);
                                    ScaffoldMessenger.of(context).showSnackBar(
                                      SnackBar(content: Text(txid), duration: const Duration(seconds: 6)),
                                    );
                                  } catch (e) {
                                    setSheetState(() {
                                      broadcasting = false;
                                      errorText = e.toString();
                                    });
                                  }
                                },
                          icon: broadcasting
                              ? const SizedBox(
                                  width: 16,
                                  height: 16,
                                  child: CircularProgressIndicator(strokeWidth: 2),
                                )
                              : const Icon(Icons.send_rounded, size: 18),
                          label: const Text('Confirm & send'),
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
      onRefresh: onRefreshBalances,
      child: ListView(
      padding: const EdgeInsets.all(16),
      children: [
        Row(
          children: [
            Expanded(child: Text('Wallet', style: textTheme.headlineSmall)),
            if (walletWords != null)
              IconButton(
                tooltip: 'Refresh balances',
                onPressed: syncingBalances ? null : () => onRefreshBalances(),
                icon: syncingBalances
                    ? const SizedBox(
                        width: 18,
                        height: 18,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      )
                    : const Icon(Icons.refresh_rounded),
              ),
          ],
        ),
        const SizedBox(height: 4),
        Text(
          'Keys stay encrypted on this device. Each coin is checked against block headers this phone gets from the coin\'s own network. Payments on their way in show while the Receive screen is open.',
          style: textTheme.bodyMedium?.copyWith(
            color: Theme.of(context).colorScheme.onSurfaceVariant,
          ),
        ),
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
                      onPressed: syncingBalances ? null : () => onRescanBalances(),
                      icon: const Icon(Icons.manage_search_rounded, size: 18),
                      label: const Text('Rescan addresses'),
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
                            '+${formatUnits(pendingBalances[ticker]!)} not checked yet',
                            style: textTheme.bodySmall?.copyWith(
                              color: Theme.of(context).colorScheme.primary,
                              fontSize: 11,
                              fontFeatures: const [FontFeature.tabularFigures()],
                            ),
                          ),
                      ],
                    ),
                  ),
                  if ((checkNotes[ticker] ?? '').isNotEmpty)
                    Text(checkNotes[ticker]!, style: textTheme.bodySmall),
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
        if (walletWords != null) ...[
          const SizedBox(height: 8),
          Text('Recent transactions', style: textTheme.titleMedium),
          const SizedBox(height: 8),
          if (txHistory.isEmpty)
            const Card(
              child: ListTile(
                leading: Icon(Icons.history_rounded),
                title: Text('No transactions yet'),
                subtitle: Text('Sends and receives appear here once this phone has read the chain.'),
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
                    '${tx.txid.length > 12 ? _shownTxid(tx.txid).substring(0, 12) : tx.txid}… · ${tx.confirmations == 0 ? 'not confirmed yet' : '${tx.confirmations} ${tx.confirmations == 1 ? 'conf' : 'confs'}'}',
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
  const _NetworkCard({required this.gatewayInfo, required this.peers, required this.offers});

  final GatewayInfo? gatewayInfo;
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
                    gatewayInfo != null ? '${gatewayInfo!.watchJobs}' : '—',
                    gatewayInfo?.watchJobs == 1 ? 'watch job' : 'watch jobs',
                  ),
                ),
              ],
            ),
            const SizedBox(height: 8),
            statTile(
              gatewayInfo != null ? '${gatewayInfo!.mobileClients}' : '—',
              gatewayInfo?.mobileClients == 1
                  ? 'mobile app connected'
                  : 'mobile apps connected',
              wide: true,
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

class _ActivityTab extends StatelessWidget {
  const _ActivityTab({required this.gatewayInfo, required this.peers, required this.problem, required this.offers, required this.swaps});

  final GatewayInfo? gatewayInfo;
  final int peers;
  final String? problem;
  final List<MarketOrder> offers;
  final ValueNotifier<List<Swap>> swaps;

  @override
  Widget build(BuildContext context) {
    final textTheme = Theme.of(context).textTheme;
    return ListView(
      padding: const EdgeInsets.all(16),
      children: [
        Text('Activity', style: textTheme.headlineSmall),
        const SizedBox(height: 4),
        Text(
          'Track the network, in-progress swaps, and open offers.',
          style: textTheme.bodyMedium?.copyWith(
            color: Theme.of(context).colorScheme.onSurfaceVariant,
          ),
        ),
        const SizedBox(height: 16),
        _NetworkCard(gatewayInfo: gatewayInfo, peers: peers, offers: offers),
        if (peers == 0 && problem != null)
          Card(
            margin: const EdgeInsets.only(bottom: 16),
            child: ListTile(leading: const Icon(Icons.wifi_off_rounded), title: const Text('No dexd connection'), subtitle: Text(problem!)),
          ),
        ValueListenableBuilder<List<Swap>>(
          valueListenable: swaps,
          builder: (context, list, _) => list.isEmpty
              ? const Card(
                  child: ListTile(
                    leading: Icon(Icons.shield_outlined),
                    title: Text('No active swaps'),
                    subtitle: Text(swapsOn ? 'Start one from the Swap tab.' : 'Swapping is not available in this app yet.'),
                  ),
                )
              : Column(
                  children: [
                    for (final s in list.take(20))
                      SwapCard(swap: s, swaps: swaps, icon: (coin) => _CoinIcon(ticker: coin, size: 28), amount: formatUnits),
                  ],
                ),
        ),
        const SizedBox(height: 8),
        if (offers.isEmpty)
          const Card(
            child: ListTile(
              leading: Icon(Icons.schedule_outlined),
              title: Text('No open offers'),
              subtitle: Text('Offers from other dexd users appear here.'),
            ),
          )
        else
          for (final o in offers)
            Card(
              margin: const EdgeInsets.only(bottom: 8),
              child: ListTile(
                leading: _CoinIcon(ticker: o.giveCoin, size: 28),
                title: Text(
                  '${formatUnits(o.giveUnits)} ${o.giveCoin} → ${formatUnits(o.getUnits)} ${o.getCoin}',
                  style: const TextStyle(fontWeight: FontWeight.w600),
                ),
                subtitle: Text(o.pair),
              ),
            ),
      ],
    );
  }
}

enum _ConnState { needsCheck, checking, connected, failed }

class _SettingsTab extends StatefulWidget {
  const _SettingsTab({
    required this.initialUrl,
    required this.initialWebhook,
    required this.initialPin,
    required this.initialSingleHomeGateway,
    required this.initialConnected,
    required this.onSaveSettings,
    required this.onConnected,
  });

  final String initialUrl;
  final String initialWebhook;
  final String initialPin;
  final bool initialSingleHomeGateway;
  final bool initialConnected;
  final Future<void> Function({
    required String gatewayUrl,
    required String webhookUrl,
    required String gatewayPin,
    required bool singleHomeGateway,
  }) onSaveSettings;
  final void Function(
    GatewayInfo? info,
    Map<String, ChainTip?> tips,
  ) onConnected;

  @override
  State<_SettingsTab> createState() => _SettingsTabState();
}

class _SettingsTabState extends State<_SettingsTab> {
  late final TextEditingController _urlController;
  late final TextEditingController _webhookController;
  late final TextEditingController _pinController;
  late bool _singleHomeGateway;
  late _ConnState _connState;
  String? _status;
  late final String _rustCoreVersion = DexRustCore.tryOpen()?.coreVersion() ?? 'unavailable on host';

  @override
  void initState() {
    super.initState();
    _urlController = TextEditingController(text: widget.initialUrl);
    _webhookController = TextEditingController(text: widget.initialWebhook);
    _pinController = TextEditingController(text: widget.initialPin);
    _singleHomeGateway = widget.initialSingleHomeGateway;
    _connState = widget.initialConnected ? _ConnState.connected : _ConnState.needsCheck;
  }

  void _markNeedsCheck() {
    if (_connState != _ConnState.needsCheck) {
      setState(() => _connState = _ConnState.needsCheck);
    }
  }

  @override
  void dispose() {
    _urlController.dispose();
    _webhookController.dispose();
    _pinController.dispose();
    super.dispose();
  }

  Future<void> _persist() => widget.onSaveSettings(
        gatewayUrl: _urlController.text.trim(),
        webhookUrl: _webhookController.text.trim(),
        gatewayPin: _pinController.text.trim(),
        singleHomeGateway: _singleHomeGateway,
      );

  Future<void> _checkGateway() async {
    setState(() {
      _connState = _ConnState.checking;
      _status = null;
    });
    final uri = Uri.tryParse(_urlController.text.trim());
    if (uri == null || !gatewayUrlAllowed(uri)) {
      setState(() {
        _connState = _ConnState.failed;
        _status = '$gatewayUrlRule (for example https://gateway.example.com).';
      });
      return;
    }
    final pin = _pinController.text.trim();
    if (pin.isNotEmpty && normalizePin(pin) == null) {
      setState(() {
        _connState = _ConnState.failed;
        _status = pinRule;
      });
      return;
    }
    await _persist();
    final client = GatewayClient(endpoint: uri, pin: _pinController.text.trim());
    try {
      final info = await client.info();
      final tips = <String, ChainTip?>{};
      for (final coin in info.coins) {
        tips[coin] = await client.chainTip(coin);
      }
      final webhook = _webhookController.text.trim();
      var pushNote = '';
      if (webhook.isNotEmpty) {
        final ok = await client.registerPushWebhook(
          identity: 'mobile-device',
          webhookUrl: webhook,
        );
        pushNote = ok ? ' · wake push registered' : ' · wake push rejected';
      }
      if (!mounted) return;
      widget.onConnected(info, tips);
      setState(() {
        _connState = _ConnState.connected;
        _status =
            'Connected: dex-gateway ${info.version} (${info.network}) — ${info.coins.join(', ')} · ${info.watchJobs} watch jobs$pushNote';
      });
    } catch (e) {
      if (!mounted) return;
      widget.onConnected(null, const {});
      setState(() {
        _connState = _ConnState.failed;
        _status = e is HandshakeException && pin.isEmpty
            ? 'This gateway uses its own certificate. Enter its fingerprint below, as the gateway prints it.'
            : 'Could not reach gateway: $e';
      });
    } finally {
      client.close();
    }
  }

  @override
  Widget build(BuildContext context) {
    final textTheme = Theme.of(context).textTheme;
    return ListView(
      padding: const EdgeInsets.all(16),
      children: [
        Text('Gateways', style: textTheme.headlineSmall),
        const SizedBox(height: 4),
        Text(
          'The phone checks that your coins are on the chain. It still relies on the gateway to list all of them, to say they are unspent, and for history and offers.',
          style: textTheme.bodyMedium?.copyWith(
            color: Theme.of(context).colorScheme.onSurfaceVariant,
          ),
        ),
        const SizedBox(height: 16),
        TextField(
          controller: _urlController,
          onChanged: (_) => _markNeedsCheck(),
          decoration: const InputDecoration(
            labelText: 'Gateway URL',
            border: OutlineInputBorder(),
          ),
        ),
        const SizedBox(height: 8),
        TextField(
          controller: _pinController,
          onChanged: (_) => _markNeedsCheck(),
          autocorrect: false,
          enableSuggestions: false,
          maxLines: 2,
          minLines: 1,
          decoration: const InputDecoration(
            labelText: 'Certificate fingerprint',
            helperText: 'Required for a gateway reached by IP address. Leave empty only if it has a domain name with a normal certificate.',
            helperMaxLines: 3,
            border: OutlineInputBorder(),
          ),
        ),
        const SizedBox(height: 8),
        TextField(
          controller: _webhookController,
          onChanged: (_) => _markNeedsCheck(),
          decoration: const InputDecoration(
            labelText: 'Push wake webhook (optional, https://…)',
            helperText: 'Not used yet: gateways do not send wake pings',
            border: OutlineInputBorder(),
          ),
        ),
        const SizedBox(height: 12),
        Builder(
          builder: (ctx) {
            final scheme = Theme.of(ctx).colorScheme;
            final (label, icon, bg, fg) = switch (_connState) {
              _ConnState.needsCheck => ('Check gateway', Icons.network_check, null, null),
              _ConnState.checking => ('Checking…', Icons.hourglass_top_rounded, null, null),
              _ConnState.connected => ('Connected', Icons.check_circle_outline, Colors.green.shade700, Colors.white),
              _ConnState.failed => ('Not connected — retry', Icons.error_outline, scheme.error, scheme.onError),
            };
            return FilledButton.icon(
              onPressed: _connState == _ConnState.checking ? null : _checkGateway,
              style: bg != null ? FilledButton.styleFrom(backgroundColor: bg, foregroundColor: fg) : null,
              icon: _connState == _ConnState.checking
                  ? const SizedBox(width: 18, height: 18, child: CircularProgressIndicator(strokeWidth: 2))
                  : Icon(icon),
              label: Text(label),
            );
          },
        ),
        if (_status != null) ...[
          const SizedBox(height: 12),
          Card(
            child: Padding(
              padding: const EdgeInsets.all(12),
              child: Text(_status!),
            ),
          ),
        ],
        const SizedBox(height: 16),
        Card(
          child: ListTile(
            leading: const Icon(Icons.memory_rounded),
            title: const Text('Embedded Rust core'),
            subtitle: Text('dex-mobile $_rustCoreVersion'),
          ),
        ),
      ],
    );
  }
}
