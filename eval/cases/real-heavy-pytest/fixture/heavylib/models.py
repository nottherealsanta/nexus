"""Small value objects shared by the pricing, order and shipping modules."""

from dataclasses import dataclass, field


@dataclass(frozen=True)
class Money:
    cents: int
    currency: str = "USD"

    def __post_init__(self):
        if not isinstance(self.cents, int) or isinstance(self.cents, bool):
            raise TypeError("cents must be an integer")

    def __add__(self, other):
        self._check(other)
        return Money(self.cents + other.cents, self.currency)

    def __sub__(self, other):
        self._check(other)
        return Money(self.cents - other.cents, self.currency)

    def _check(self, other):
        if not isinstance(other, Money) or other.currency != self.currency:
            raise ValueError("currency mismatch")

    def formatted(self):
        sign = "-" if self.cents < 0 else ""
        absolute = abs(self.cents)
        return f"{sign}{self.currency} {absolute / 100:.2f}"


@dataclass(frozen=True)
class Product:
    sku: str
    name: str
    price_cents: int
    weight_g: int = 250
    tax_bps: int = 725


@dataclass
class LineItem:
    sku: str
    quantity: int
    unit_price_cents: int
    weight_g: int = 250
    discount_bps: int = 0

    @property
    def gross_cents(self):
        return self.quantity * self.unit_price_cents

    @property
    def weight_total_g(self):
        return self.quantity * self.weight_g


@dataclass
class Order:
    order_id: str
    items: list = field(default_factory=list)
    currency: str = "USD"
    shipping_cents: int = 0
    discount_bps: int = 0

    def add(self, item):
        if not isinstance(item, LineItem):
            raise TypeError("expected LineItem")
        self.items.append(item)
        return self

    @property
    def item_count(self):
        return sum(item.quantity for item in self.items)

    @property
    def weight_g(self):
        return sum(item.weight_total_g for item in self.items)


def make_product(sku, name, price_cents, weight_g=250, tax_bps=725):
    return Product(sku=sku, name=name, price_cents=int(price_cents), weight_g=int(weight_g), tax_bps=int(tax_bps))


def line_item_total(item):
    if not isinstance(item, LineItem):
        raise TypeError("expected LineItem")
    return item.quantity * item.unit_price_cents


def order_skus(order):
    return [item.sku for item in order.items]


def order_weight_kg(order):
    return order.weight_g / 1000


def product_summary(product):
    return f"{product.sku} {product.name} {product.price_cents} {product.weight_g}g"


class Catalog:
    def __init__(self):
        self.products = {}

    def add(self, product):
        if product.sku in self.products:
            raise ValueError("duplicate sku")
        self.products[product.sku] = product
        return product

    def get(self, sku):
        return self.products.get(sku)

    def all(self):
        return [self.products[sku] for sku in sorted(self.products)]
