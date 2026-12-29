# Price a user's Sky benchmark

[По-русски](#как-сравнить-свои-прогоны) · [Study and rates](RESULTS.md) · [Offline calculator](../scripts/sky_costs.py)

Start from **the user's runs and the rates for the actual routes**. Ask for the missing counters or rate card if needed. Published Sky percentages describe a different run. The calculator uses Python 3 and the standard library, makes no model calls and reads only local JSON files.

> Compare my saved runs using my rates. Show a table of passes, time, cache hits, estimated API costs for each model, total USD and savings in USD and percent. Include retries and flag any missing data.

## An existing BENCHMARK.json

A native `sky-rs benchmark` report contains `codex.usage` for solo, `codex_sky.usage` for the second parent and `codex_sky.worker_usage` for the worker. Use those three records once. The combined counters overlap. The native report records the requested and configured model names. Check the actual routes before matching rates. Running the benchmark itself consumes model quota.

Save a `rates.json` keyed by those exact names. For example, these **study rates** are in USD per million tokens. Replace both the names and prices for your run.

```json
{
  "gpt-6.3-astra": {"input": 8, "cached": 0.40, "output": 40},
  "gpt-6-luna": {"input": 0.10, "cached": 0.01, "output": 0.50}
}
```

```sh
python3 -B scripts/sky_costs.py BENCHMARK.json --rates rates.json --markdown
```

In Sky 6.0.0, the packaged helper sits next to the extracted `sky-rs` executable. Substitute `sky-package/sky_costs.py` for the repository path. The installation prefix holds the binary and reference skill. Keep the extracted helper for offline pricing. Omit `--markdown` for JSON.

## Your own coding or PR tasks

Pair the same task and starting files, model effort, allowed tools and acceptance checks. Keep the main agent's model fixed. Alternate which side goes first. Record all attempts, including failed checks, timeouts, gateway retries and any parent follow-up after the worker finishes. Use the same delivery boundary and stop condition. Count every disjoint response once. A repeated receipt or a gateway copy of the same response does not add another charge.

For a compact MCP response, use `sky_result` with the **original** project and request ID and read `final.result.usage`. This recovers worker counters without a new delegation. Obtain parent usage separately from the client. A provider-reported cache hit is evidence of a discounted read. A repeated prompt by itself is insufficient.

For multiple pairs, use the format below. Each usage row may represent a single request or a disjoint aggregate for a single role and model. Include additional entries for retries or workers. Use a new pair ID for a full repeat. `accepted` is the result of the declared checks. Seconds are elapsed time for that arm, including worker waits. Keep unmetered attempts as incomplete rows with null counters. The following numbers are a tiny **synthetic example**.

```json
{
  "pairs": [{
    "suite": "review",
    "id": "p1",
    "solo": {
      "accepted": true,
      "seconds": 10,
      "usage": [
        {"role":"parent","model":"gpt-6.3-astra","input_tokens":100,"cached_input_tokens":40,"output_tokens":10}
      ]
    },
    "sky": {
      "accepted": true,
      "seconds": 20,
      "usage": [
        {"role":"parent","model":"gpt-6.3-astra","input_tokens":100,"cached_input_tokens":80,"output_tokens":2},
        {"role":"worker","model":"gpt-6-luna","input_tokens":100,"cached_input_tokens":50,"output_tokens":20}
      ]
    }
  }]
}
```

```sh
python3 -B scripts/sky_costs.py pairs.json --rates rates.json --markdown
```

With the sample rates the example costs $0.000896 solo and $0.0002875 with Sky. The Sky parent accounts for $0.000272 and the worker for $0.0000155. The estimated saving is **$0.0006085 (67.9129%)**. A paired file can carry its own `rates_per_million` object, like the [RC4 dataset](../research/sky-5.0.8-rc4.json). An explicit `--rates` replaces that object.

## What to report

For a model with inclusive input `I`, cached reads `C` and output `O`, price the rows as follows.

```text
USD = ((I − C) × input_rate + C × cached_rate + O × output_rate) / 1,000,000
cache_hit_pct = 100 × sum(C) / sum(I)
saved_usd = solo_usd − sky_usd
savings_pct = 100 × saved_usd / solo_usd
usd_per_pass = total_usd / accepted
```

Normalize provider counters to this convention first. Count reasoning only once if included in output. For providers with additional charges such as cache writes, use their tariff separately. The helper flags explicit cache writes as unsupported. It does not retrieve prices, infer subscription debits or measure provider-side costs hidden from the client.

Show the user **both quality and cost** in the same comparison. Include the build, workflow, models, rate basis, attempts, accepted count, elapsed time, cached/total input per model, output, parent USD, worker USD, total USD, USD per pass and savings. Keep negative savings visible. If acceptance differs, explain the difference before drawing conclusions. Use summed costs for each arm instead of averaging percentages.

Missing prices, partial usage, an estimated receipt or unknown cache coverage produce `null` for affected costs and savings, a `missing` list and exit code 2. A measured zero is valid. A zero baseline or zero accepted results leaves the corresponding ratio undefined. Keep private prompts, credentials, paths and raw logs out of public reports.

## Как сравнить свои прогоны

> $sky-info, посчитай стоимость API на моих прогонах по моим тарифам. Покажи в таблице зачёты, время, стоимость и экономию в долларах и процентах. Для каждой модели укажи цену и попадания в кеш. Учти повторы и укажи, каких данных не хватает.

Если рядом лежат распакованный архив, отчёт и тарифы, получить готовые таблицы можно без новых запросов к моделям.

```sh
python3 -B sky-package/sky_costs.py BENCHMARK.json --rates rates.json --markdown
```

1. Сравните чистый Codex и тот же Codex со Sky на одинаковых заданиях. Сохраните проверки, число принятых решений и время. Включите все оплачиваемые попытки, ошибки и повторы, в том числе работу агента после ответа воркера.
2. Возьмите `BENCHMARK.json` или подготовьте `pairs.json` по примеру выше. В обычной квитанции Sky есть расход воркера. Для короткого ответа запросите `sky_result` с прежним ID. Счётчики основного агента возьмите отдельно у клиента. Дубликаты из шлюза и итоговые строки второй раз не складывайте.
3. Сохраните точные цены моделей в `rates.json` за миллион токенов. Укажите ставки входа без кеша, чтения из кеша и выхода. Если кеш уже входит во входные токены, вычтите его один раз перед расчётом обычного входа. Рассуждения, включённые в выход, отдельно не оплачивайте в расчёте.
4. Запустите одну из команд выше. Покажите цену API на обеих сторонах, расходы каждой модели, долю кеша, время, зачёты, цену за зачёт и разницу в долларах и процентах. Если данных не хватает, назовите пробел. Суммы по тарифам могут отличаться от списаний по подписке.

[Как читать квитанции](RUN-DIAGNOSTICS.ru.md) · [Результаты автора](RESULTS.ru.md) · [Вернуться к Sky](../README.ru.md)
