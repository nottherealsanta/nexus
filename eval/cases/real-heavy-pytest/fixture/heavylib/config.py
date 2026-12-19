"""Configuration defaults and validation for the heavy service."""

from dataclasses import dataclass


@dataclass(frozen=True)
class Settings:
    currency: str = "USD"
    tax_bps: int = 725
    max_sku_length: int = 24
    low_stock_threshold: int = 5
    free_shipping_cents: int = 7_500
    default_weight_g: int = 250
    max_box_weight_g: int = 1_000
    cache_limit: int = 256
    audit_limit: int = 512


DEFAULT_SETTINGS = Settings()


def normalize_currency(value):
    text = str(value or "USD").strip().upper()
    if len(text) != 3 or not text.isalpha():
        raise ValueError("currency must be a three-letter code")
    return text


def validate_sku(sku, settings=DEFAULT_SETTINGS):
    text = str(sku).strip().upper()
    if not text or len(text) > settings.max_sku_length:
        raise ValueError("invalid sku length")
    return text


def validate_quantity(quantity):
    if isinstance(quantity, bool) or not isinstance(quantity, int) or quantity < 0:
        raise ValueError("quantity must be a non-negative integer")
    return quantity


def validate_percent_bps(value):
    if not isinstance(value, int) or value < 0 or value > 10_000:
        raise ValueError("basis points out of range")
    return value


def merged_settings(overrides=None, base=DEFAULT_SETTINGS):
    if not overrides:
        return base
    allowed = set(Settings.__dataclass_fields__)
    unknown = set(overrides) - allowed
    if unknown:
        raise ValueError(f"unknown settings: {sorted(unknown)}")
    values = {name: getattr(base, name) for name in allowed}
    values.update(overrides)
    return Settings(**values)


def describe(settings=DEFAULT_SETTINGS):
    return (
        f"currency={settings.currency} tax_bps={settings.tax_bps} "
        f"free_shipping={settings.free_shipping_cents} box={settings.max_box_weight_g}g"
    )


def with_defaults(overrides=None):
    return merged_settings(overrides or {})


def currency_precision(currency):
    text = normalize_currency(currency)
    return 0 if text in {"JPY", "KRW"} else 2


def format_percent_bps(value):
    validate_percent_bps(value)
    return f"{value // 100}.{value % 100:02d}%"


def default_tax_for(currency):
    text = normalize_currency(currency)
    return {"USD": 725, "CAD": 500, "EUR": 1900, "GBP": 2000}.get(text, 0)


def describe_overrides(overrides):
    settings = merged_settings(overrides)
    return ",".join(f"{name}={getattr(settings, name)}" for name in sorted(Settings.__dataclass_fields__))
