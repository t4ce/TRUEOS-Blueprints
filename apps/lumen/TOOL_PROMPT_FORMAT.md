# LFM2.5 tool-call prompt format

This is the native format LFM2.5 was trained on, and the format the Lumen
`/v1/responses` path now emits.

## System prompt (rendered)

The tool definitions are serialized as an OpenAI function array and appended to
the system prompt:

```text
Only call tools using exactly <|tool_call_start|>[name(arg="value")]<|tool_call_end|>, with no surrounding text. List of tools: [{"type":"function","function":{"name":"get_weather","description":"Get the current weather for a city.","parameters":{"type":"object","properties":{"city":{"type":"string","description":"City name"}},"required":["city"]}}}]
```

## Expected model reply

The model fills one Pythonic call between the markers:

```text
<|tool_call_start|>[get_weather(city="Paris")]<|tool_call_end|>
```

Parallel calls are comma-separated inside one bracket pair. String arguments
are single-quoted; numbers, booleans, `null`, objects, and arrays keep their
Python/JSON literals.

## References

- Canonical chat template:
  `LiquidAI/LFM2.5-1.2B-Instruct` `chat_template.jinja`
- Reference parser and grammar:
  `ggml-org/llama.cpp` `common/parsers/lfm2.cpp`
- Template-derived auto-parser:
  `ggml-org/llama.cpp` `docs/autoparser.md`
