"""Public listings mapped to the instrument names in crates/venues/src."""

from __future__ import annotations

from datetime import date, datetime, timezone
import hashlib
import json
import os
import re

from monte.paper.trading import Market

Entry = dict[str, str | int]


def _part(value: str) -> str:
    # Match venues::evm::market_definition::symbol_part.
    if len(value.encode()) > 64 or not re.fullmatch(r"[a-zA-Z0-9₮](?:[a-zA-Z0-9₮._ -]*[a-zA-Z0-9₮])?", value):
        return ""
    return re.sub("[^a-zA-Z0-9]", "", value.replace("₮", "T")).upper()


def _pair(base: str, quote: str) -> str:
    a, b = _part(base), _part(quote)
    return a + b if a and b else ""


def _symbols(*values):
    # market_rest::validate_symbol rejects separators and lowercase letters.
    return all(re.fullmatch("[A-Z0-9]+", value) for value in values)


def _category(symbol, perp):
    return {"category": "perp" if perp else "spot", "symbol": symbol}


def extended(get):
    for row in get("https://api.starknet.extended.exchange/api/v1/info/markets")["data"]:
        if (not row["active"] or row.get("isRfq") or row["collateralAssetName"] not in ("USD", "USDC")
                or row["type"] not in ("PERPETUAL", "SPOT")):
            continue
        asset = row["assetName"]
        if not _part(asset):
            continue
        spot = row["type"] == "SPOT"
        if spot:
            asset = asset.removesuffix("SPOT") or asset
        # Extended drops non-ASCII characters, including ₮.
        base = re.sub("[^A-Za-z0-9]", "", asset).upper()
        if base:
            yield base + ("USDC" if spot else "USDCP"), Market({"market": row["name"]}, "extended", row)


def gate(get):
    url = "https://api.gateio.ws/api/v4/"
    for row in get(url + "spot/currency_pairs"):
        base, quote = row["base"], row["quote"]
        if row["trade_status"] == "tradable" and _symbols(base, quote) and row["id"] == base + "_" + quote:
            yield base + quote, _category(row["id"], False)
    for row in get(url + "futures/usdt/contracts"):
        name = row["name"]
        if (row["type"] == "direct" and not row["in_delisting"] and row["status"] == "trading"
                and re.fullmatch("[A-Z0-9]+_USDT", name) and float(row["quanto_multiplier"]) > 0
                and float(row["order_price_round"]) > 0):
            yield name.replace("_", "") + "P", _category(name, True)


def bitget(get):
    for category in ("SPOT", "USDT-FUTURES"):
        perp = category != "SPOT"
        for row in get("https://api.bitget.com/api/v3/market/instruments?category=" + category)["data"]:
            symbol = row["symbol"]
            if row["status"] != "online" or row["category"] != category or not _symbols(
                    symbol, row["baseCoin"], row["quoteCoin"]):
                continue
            if perp and (row["quoteCoin"] != "USDT" or row["type"] != "perpetual"):
                continue
            yield symbol + ("P" if perp else ""), Market(_category(symbol, perp), "bitget", row)


def kucoin(get):
    for kind in ("SPOT", "FUTURES"):
        url = "https://api.kucoin.com/api/ua/v1/market/instrument?tradeType=" + kind
        for row in get(url)["data"]["list"]:
            base, quote = row["baseCurrency"], row["quoteCurrency"]
            if row["tradingStatus"] != "1" or not _symbols(base, quote):
                continue
            if kind == "SPOT":
                if row["symbol"] == base + "-" + quote:
                    yield base + quote, _category(row["symbol"], False)
            elif (row["contractType"] == "0" and row["isInverse"] is False
                  and row["settlementCurrency"] == quote and float(row["unitSize"]) > 0):
                yield ("BTC" if base == "XBT" else base) + quote + "P", _category(row["symbol"], True)


def cdc(get):
    for row in get("https://api.crypto.com/exchange/v1/public/get-instruments")["result"]["data"]:
        if not row["tradable"] or row["inst_type"] not in ("CCY_PAIR", "PERPETUAL_SWAP"):
            continue
        perp = row["inst_type"] == "PERPETUAL_SWAP"
        if perp and float(row["contract_size"]) != 1:
            continue
        base, quote = row["base_ccy"], row["quote_ccy"]
        if _symbols(base, quote) and re.fullmatch("[A-Za-z0-9_-]+", row["symbol"]):
            yield base + quote + ("P" if perp else ""), {"instrument_name": row["symbol"]}


def upbit(get):
    for row in get("https://api.upbit.com/v1/market/all"):
        quote, _, base = row["market"].partition("-")
        yield _pair(base, quote), {"market": row["market"]}


def edgex(get):
    meta = get("https://edgex-prod-v2.edgex.exchange/api/v2/public/meta/getMetaData")["data"]
    usdc = {c["coinId"] for c in meta["coinList"] if c["coinName"] == "USDC"}
    for row in meta["contractList"]:
        name = row["contractName"]
        if (row["enableTrade"] and row["quoteCoinId"] in usdc and name.endswith("USDC")
                and _symbols(name) and re.fullmatch("[0-9]+", row["contractId"])):
            yield name + "P", Market({"contract_id": row["contractId"]}, "edgex", row)


def _linear(rows):
    for row in rows:
        if (row["status"] == "TRADING" and row["contractType"] == "PERPETUAL"
                and row["marginAsset"] == row["quoteAsset"] and _symbols(row["symbol"])
                and row["symbol"] == row["baseAsset"] + row["quoteAsset"]):
            yield row["symbol"] + "P", row


def aster(get):
    for name, row in _linear(get("https://fapi.asterdex.com/fapi/v3/exchangeInfo")["symbols"]):
        yield name, {"symbol": row["symbol"]}


def based(get):
    for name, row in _linear(get("https://api.based.trade/fapi/v1/exchangeInfo")["symbols"]):
        yield name, Market(_category(row["symbol"], True), "based", row)


def atlas(get):
    body = {"jsonrpc": "2.0", "id": 1, "method": "atlas.getSymbols", "params": {}}
    for row in get("https://api.atlas.layerzero.network/market/rpc", body)["result"]:
        market = row.get("marketId")
        if (market is not None and row["status"] == "ACTIVE" and float(row["multiplier"]) == 1
                and (row["kind"], market >> 32) in (("spot", 0), ("perp", 1))):
            pair = _pair(row["baseAsset"], row["quoteAsset"])
            if pair:
                yield pair + ("P" if row["kind"] == "perp" else ""), Market({"market_id": market}, "atlas", row)


def arcus(get):
    for row in get("https://api.arcus.xyz/v1/markets")["markets"]:
        base = row["baseAsset"].upper()
        if (row["status"] in ("ONLINE", "POST_ONLY") and row["type"] == "PERPETUAL"
                and row["quoteAsset"] == "USD" and _symbols(base)):
            yield base + "USDGP", Market({"market": row["marketDisplayName"]}, "arcus", row)


def bulk(get):
    for row in get("https://mainnet-api1.bulk.trade/api/v1/exchangeInfo"):
        base = row["baseAsset"].upper()
        if (row["status"] == "TRADING" and row["quoteAsset"] == "USD"
                and row["symbol"].endswith("-USD") and _symbols(base)):
            yield base + "USDCP", {"symbol": row["symbol"]}


def bullet(get):
    for row in get("https://tradingapi.bullet.xyz/fapi/v1/exchangeInfo")["symbols"]:
        base = row["baseAsset"].upper()
        if (row["status"] == "TRADING" and "Perp" in row["contractType"]
                and row["quoteAsset"] == row["marginAsset"] == "USD" and _symbols(base)):
            yield base + "USDCP", {"symbol": row["symbol"]}


def gum(get):
    for row in get("https://api.gum.ag/perps/markets"):
        base = row["symbol"].upper()
        if row.get("status", "active") == "active" and _symbols(base):
            yield base + "USDCP", {"symbol": row["symbol"]}


def ondo(get):
    for row in get("https://api.ondoperps.xyz/v1/markets")["result"]["perps"]["tradingPairs"]:
        name = row["market"]
        if row.get("disabled") or row["tradingState"] != "TRADING":
            continue
        if name.endswith("-USD.P") and _symbols(name[:-6].upper()):
            yield name[:-6].upper() + "USDP", Market({"market": name}, "ondo", row)


def phoenix(get):
    for row in get("https://perp-api.phoenix.trade/v1/view/exchange")["markets"]:
        base = _part(row["symbol"])
        if base and row["marketStatus"] == "active":
            yield base + "USDCP", {"symbol": row["symbol"]}


def qfex(get):
    for row in get("https://api.qfex.com/refdata")["data"]:
        pair = _pair(row["base_asset"], row["quote_asset"])
        if pair and row["status"] == "ACTIVE":
            yield pair + "P", Market({"symbol": row["symbol"]}, "qfex", row)


def travix(get):
    for row in get("https://beta.perp.travix.finance/api/v1/contract/pairs")["contracts"]:
        pair = _pair(row["trade_coin"], row["settle_coin"])
        if pair and row["id"] > 0 and row["status"] == 1:
            yield pair + "P", {"symbol": row["symbol"]}


def _poly_part(text, limit):
    # Match polymarket::sanitize_part, including truncation before a pending dash.
    clean = re.sub("[^a-zA-Z0-9 -]", "", text)
    return re.sub("[- ]+", "-", clean).strip("-")[:limit].rstrip("-").upper()


def polymarket(get):
    # Keep refresh bounded. Other tokens can still be registered by native ID.
    url = "https://gamma-api.polymarket.com/markets?active=true&closed=false&order=volume24hr&ascending=false&limit=100"
    for row in get(url):
        if not row.get("enableOrderBook") or not row.get("acceptingOrders") or row.get("closed"):
            continue
        slug = _poly_part(row["slug"], 32)
        try:
            tokens = json.loads(row["clobTokenIds"])
            outcomes = json.loads(row["outcomes"])
        except (ValueError, KeyError, TypeError):
            continue
        if not slug or not isinstance(tokens, list) or not isinstance(outcomes, list) or len(tokens) != len(outcomes):
            continue
        for token, label in zip(tokens, outcomes):
            outcome = _poly_part(label, 12)
            if outcome and re.fullmatch("[0-9]{1,80}", token):
                digest = hashlib.sha256(token.encode()).hexdigest()[:8].upper()
                yield f"{slug}_{outcome}_{digest}", {"token_id": token}


_FX = set("AUD BRL CAD CHF CNH EUR GBP HKD INR JPY KRW MXN NOK NZD SEK SGD TRY USD ZAR".split())


def kalshi(get):
    url = "https://external-api.kalshi.com/trade-api/v2/"
    for row in get(url + "margin/markets?limit=200")["markets"]:
        ticker = row["ticker"].upper()
        if row["status"] != "active" or not re.fullmatch("[A-Z0-9_.-]+", ticker):
            continue
        stem = re.sub(r"(PERP|FUTURE)[0-9]*$", "", ticker.removeprefix("KX"))
        fx = (row.get("asset_class", "").upper() == "FX" or row.get("underlying_ticker", "").upper().startswith("FX.")
              or (stem[:3] in _FX and stem[3:] in _FX))
        yield "PERP." + stem + ("P" if fx else "USDP"), {"category": "perp", "ticker": ticker}
    for row in get(url + "markets?status=open&limit=1000&mve_filter=exclude")["markets"]:
        ticker = row["ticker"].upper()
        if row["status"] == "active" and row["market_type"] == "binary" and re.fullmatch("[A-Z0-9_.-]+", ticker):
            yield ticker, {"category": "event", "ticker": ticker}


def aftermath_perps(get):
    for row in get("https://aftermath.finance/api/perpetuals/markets", {})["marketDatas"]:
        market = row["market"]
        symbol = market["marketParams"].get("baseAssetSymbol") or row.get("metadata", {}).get("symbol", "")
        if symbol.endswith("USD") and re.fullmatch("0x[a-fA-F0-9]{64}", market["objectId"]):
            pair = _pair(symbol[:-3], market["collateralCoinType"].split("::")[-1])
            if pair:
                yield pair + "P", {"clearing_house_id": market["objectId"]}


def pyth(get):
    channels = ("real_time", "fixed_rate@50ms", "fixed_rate@200ms", "fixed_rate@1000ms")
    allowed = channels[:channels.index(os.getenv("PYTH_PRO_CHANNEL", "fixed_rate@200ms")) + 1]
    for row in get("https://pyth.dourolabs.app/v1/symbols"):
        if row["state"] != "stable" or row["asset_type"] == "funding-rate" or row["min_channel"] not in allowed:
            continue
        parts = [re.sub("[^A-Za-z0-9]", "", part.replace("+", "PLUS").replace("*", "STAR")).upper()
                 for part in row["symbol"].split(".")]
        name = ".".join(parts)
        if all(parts) and not name.startswith("PERP.") and (not name.endswith("P") or name.endswith("GBP")):
            yield name, {"pyth_lazer_id": row["pyth_lazer_id"]}


def _pendle_market(row, lob):
    address = row["address"].lower()
    if not re.fullmatch("0x[a-f0-9]{40}", address) or not row["isActive"]:
        return
    if lob and not row["isWhitelistedLimitOrder"]:
        return
    if row["pt"]["decimals"] != row["yt"]["decimals"] or row["pt"]["decimals"] != row["accountingAsset"]["decimals"]:
        return
    expiry = date.fromisoformat(row["expiry"][:10])
    if expiry <= datetime.now(timezone.utc).date():
        return
    month = "JAN FEB MAR APR MAY JUN JUL AUG SEP OCT NOV DEC".split()[expiry.month - 1]
    sy = row["sy"]["symbol"].strip().upper().removeprefix("SY-").removesuffix("-SCALED18")
    asset = _part(sy.strip(".-_ ")) or _part(row["pt"]["symbol"])
    if asset:
        for kind in ("PT", "YT"):
            name = f"{row['chainId']}.{kind}_{asset}_{expiry.day:02}{month}{expiry.year}_{address[2:8].upper()}"
            yield name, {"chain_id": row["chainId"], "market_address": address, "kind": kind.lower()}


def _pendle_chain(get, chain, lob):
    # The API limits each page to 100 rows, including expired contracts.
    for offset in range(0, 2000, 100):
        page = get(f"https://api-v2.pendle.finance/core/v1/{chain}/markets?limit=100&skip={offset}")
        for row in page["results"]:
            if row["chainId"] == chain:
                yield from _pendle_market(row, lob)
        if offset + 100 >= page["total"] or not page["results"]:
            break


def pendle(get):
    # The on-chain recorder accepts a single chain per process.
    yield from _pendle_chain(get, 143, False)


def pendle_lob(get):
    for chain in (143, 1, 56, 196, 999, 4663, 8453, 9745, 42161):
        yield from _pendle_chain(get, chain, True)


LISTINGS = {
    "pyth": pyth, "pendle": pendle, "pendle_lob": pendle_lob,
    "arcus": arcus, "aster": aster, "atlas": atlas, "based": based, "bitget": bitget,
    "bulk": bulk, "bullet": bullet, "cdc": cdc, "edgex": edgex, "extended": extended,
    "gate": gate, "gum": gum, "kucoin": kucoin, "ondo": ondo, "phoenix": phoenix,
    "polymarket": polymarket, "qfex": qfex, "travix": travix, "upbit": upbit,
    "kalshi": kalshi, "aftermath_perps": aftermath_perps,
}

# Selected native IDs from the recorder examples and venue definition tests.
# These markets have no public HTTP listing with all required identifiers.
PRESETS = {
    "hellotrade": {base + "USDCP": {"native_id": base}
                   for base in "BTC ETH SOL QQQ SPY NVDA TSLA EWY AMZN XAU XAG".split()},
    "crystal": {"MONUSDC": {"market_address": "0x39fAE95717cfD4bdA22317F1c124660A166b6BEc"}},
    "kuru2": {
        "MONUSDC": {"market_address": "0xc9dE998e272d59a19CEA3783C8dd44f87A86405D"},
        "WETHUSDC": {"market_address": "0x8121EE960066e4344A213F9aC7502395502aEe7a"},
        "CBBTCUSDC": {"market_address": "0xAE8E0cf4A9ff696b5f6EC0B1339200EB4c09E422"},
        "XAUT0USDC": {"market_address": "0x9d29630Ae2DCf02cB0Cf05e17F45D95f01f15798"},
        "NVDAXUSDC": {"market_address": "0xf3FB2ec6ffb2A24506769bfaA3aD9B1EeB7D41Eb"},
        "SPYXUSDC": {"market_address": "0xBb180c8B6D3eE0b4316B224C53B80dC4e354d24F"},
        "QQQXUSDC": {"market_address": "0xEdf008258139ee23cf2bDB9C360f69131dC72708"},
        "TSLAXUSDC": {"market_address": "0xf884c7631a7150F28c139a3A9f8B669258b5b285"},
        "EWYXUSDC": {"market_address": "0xED3727e833200c849fbd18e15eD0D091c9B0F3aF"},
        "ANTXUSDC": {"market_address": "0xf2f7aa2d909af0791cb32e1fabae84aa3ffd834a"},
    },
    "univ3": {"143.MONUSDC_3000": {"chain_id": 143, "pool_address": "0x659bd0bc4167ba25c62e05656f78043e7ed4a9da"}},
    "univ4": {"143.MONUSDC_500": {
        "chain_id": 143, "pool_id": "0x18a9fc874581f3ba12b7898f80a683c66fd5877fd74b26a85ba9a3a79c549954",
        "currency0": "0x" + "0" * 40, "currency1": "0x754704bc059f8c67012fed69bc8a327a5aafb603",
        "fee": 500, "tick_spacing": 10, "hooks": "0x" + "0" * 40,
    }},
    "slipstream": {"8453.ETHUSDC_100": {"chain_id": 8453, "pool_address": "0xb2cc224c1c9fee385f8ad6a55b4d94e92359dc59"}},
    "databento": {"EQUSM." + symbol: {"raw_symbol": symbol}
                  for symbol in "SPY QQQ DIA IWM AAPL AMZN GOOGL META MSFT NVDA TSLA".split()},
}
