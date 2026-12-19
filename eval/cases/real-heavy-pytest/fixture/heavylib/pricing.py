"""Pricing, discounts, tax and rounding rules."""

from .config import DEFAULT_SETTINGS, validate_percent_bps


def round_half_up_cents(numerator, denominator=1):
    if denominator <= 0:
        raise ValueError("denominator must be positive")
    sign = -1 if numerator < 0 else 1
    value = abs(numerator)
    rounded = (value + denominator // 2) // denominator
    return sign * rounded


def discount_cents(cents, discount_bps):
    """Discount amount rounded half up to the nearest cent."""
    if cents < 0:
        raise ValueError("cents must not be negative")
    validate_percent_bps(discount_bps)
    return (cents * discount_bps) // 10_000


def apply_discount(cents, discount_bps):
    return cents - discount_cents(cents, discount_bps)


def tax_cents(cents, tax_bps=DEFAULT_SETTINGS.tax_bps):
    if cents < 0:
        raise ValueError("cents must not be negative")
    if tax_bps < 0:
        raise ValueError("tax must not be negative")
    return round_half_up_cents(cents * tax_bps, 10_000)


def line_total(item, apply_item_discount=True):
    gross = item.quantity * item.unit_price_cents
    if apply_item_discount and item.discount_bps:
        gross = apply_discount(gross, item.discount_bps)
    return gross


def subtotal(order):
    return sum(line_total(item) for item in order.items)


def order_total(order, settings=DEFAULT_SETTINGS):
    base = apply_discount(subtotal(order), order.discount_bps)
    tax = tax_cents(base, settings.tax_bps)
    return base + tax + order.shipping_cents


def marginal_price(unit_price_cents, quantity, thresholds=(10, 50, 100)):
    if quantity <= 0:
        return unit_price_cents
    if quantity >= thresholds[2]:
        return round_half_up_cents(unit_price_cents * 85, 100)
    if quantity >= thresholds[1]:
        return round_half_up_cents(unit_price_cents * 90, 100)
    if quantity >= thresholds[0]:
        return round_half_up_cents(unit_price_cents * 95, 100)
    return unit_price_cents


def bundle_price(items, settings=DEFAULT_SETTINGS):
    if len(items) < 2:
        return subtotal(type("Order", (), {"items": list(items)})())
    totals = [line_total(item) for item in items]
    cheapest = min(totals)
    return sum(totals) - apply_discount(cheapest, 500)


def price_with_shipping_free_threshold(total_cents, shipping_cents, settings=DEFAULT_SETTINGS):
    if total_cents >= settings.free_shipping_cents:
        return total_cents
    return total_cents + shipping_cents


def effective_tax_rate(cents, settings=DEFAULT_SETTINGS):
    if cents <= 0:
        return 0.0
    return tax_cents(cents, settings.tax_bps) / cents


def tier_discount_bps(quantity):
    if quantity >= 100:
        return 1_500
    if quantity >= 50:
        return 1_000
    if quantity >= 10:
        return 500
    return 0


def order_lines_priced(order):
    return [(item.sku, line_total(item)) for item in order.items]


def cheapest_item(order):
    if not order.items:
        return None
    return min(order.items, key=line_total)


def most_expensive_item(order):
    if not order.items:
        return None
    return max(order.items, key=line_total)


def line_discount(item):
    return discount_cents(item.quantity * item.unit_price_cents, item.discount_bps)


def tax_inclusive_total(cents, tax_bps):
    if tax_bps >= 10_000:
        raise ValueError("tax rate must be below 100%")
    exclusive = round_half_up_cents(cents * 10_000, 10_000 + tax_bps)
    return exclusive + tax_cents(exclusive, tax_bps)


def compare_prices(left_cents, right_cents):
    return (left_cents > right_cents) - (left_cents < right_cents)


def aggregate_by_sku(items):
    totals = {}
    for item in items:
        totals[item.sku] = totals.get(item.sku, 0) + line_total(item)
    return dict(sorted(totals.items()))
