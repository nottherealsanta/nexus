"""Order orchestration over inventory, pricing and shipping."""

from .config import DEFAULT_SETTINGS, validate_quantity, validate_sku
from .models import LineItem, Order
from . import inventory as inventory_module
from . import pricing, shipping


class OrderService:
    def __init__(self, inventory=None, settings=DEFAULT_SETTINGS):
        self.inventory = inventory or inventory_module.Inventory(settings)
        self.settings = settings
        self.orders = {}

    def create(self, order_id, currency=None):
        if not order_id:
            raise ValueError("order id required")
        if order_id in self.orders:
            raise ValueError("duplicate order")
        order = Order(order_id=order_id, currency=currency or self.settings.currency)
        self.orders[order_id] = order
        return order

    def add_item(self, order_id, sku, quantity, unit_price_cents, weight_g=250, discount_bps=0):
        order = self.orders.get(order_id)
        if order is None:
            raise KeyError(order_id)
        validate_sku(sku, self.settings)
        validate_quantity(quantity)
        if quantity == 0:
            return order
        order.add(
            LineItem(
                sku=sku,
                quantity=quantity,
                unit_price_cents=unit_price_cents,
                weight_g=weight_g,
                discount_bps=discount_bps,
            )
        )
        return order

    def quote(self, order_id):
        order = self.orders[order_id]
        boxes = shipping.estimate_boxes(order.weight_g, self.settings.max_box_weight_g)
        order.shipping_cents = shipping.shipping_cents(order.weight_g, "US", self.settings)
        total = pricing.order_total(order, self.settings)
        return {
            "order_id": order_id,
            "items": order.item_count,
            "boxes": boxes,
            "shipping_cents": order.shipping_cents,
            "total_cents": total,
        }

    def reserve(self, order_id):
        order = self.orders[order_id]
        reserved = []
        try:
            for item in order.items:
                self.inventory.reserve(item.sku, item.quantity)
                reserved.append(item)
        except ValueError:
            for item in reserved:
                self.inventory.release(item.sku, item.quantity)
            raise
        return len(reserved)

    def confirm(self, order_id):
        order = self.orders[order_id]
        quote = self.quote(order_id)
        for item in order.items:
            self.inventory.commit_reservation(item.sku, item.quantity)
        order.status = "confirmed"
        return quote

    def cancel(self, order_id):
        order = self.orders[order_id]
        for item in order.items:
            try:
                self.inventory.release(item.sku, item.quantity)
            except ValueError:
                pass
        order.status = "cancelled"
        return True


def preview_order(items, settings=DEFAULT_SETTINGS):
    order = Order(order_id="preview", currency=settings.currency)
    for item in items:
        order.add(item)
    return pricing.order_total(order, settings)


def order_digest(order):
    return f"{order.order_id}:{order.currency}:{order.item_count}:{order.weight_g}"


def filter_items(order, predicate):
    return [item for item in order.items if predicate(item)]


def total_quantity(order):
    return sum(item.quantity for item in order.items)


def total_weight_kg(order):
    return order.weight_g / 1000


def shipping_zone_for_country(country):
    code = str(country).upper()
    if code in {"US", "USA"}:
        return "US"
    if code in {"CA", "CAN"}:
        return "CA"
    if code in {"GB", "DE", "FR", "ES", "IT", "NL"}:
        return "EU"
    return "APAC"


def quote_zone(order_id, service, country):
    order = service.orders[order_id]
    zone = shipping_zone_for_country(country)
    boxes = shipping.estimate_boxes(order.weight_g, service.settings.max_box_weight_g)
    return {
        "zone": zone,
        "boxes": boxes,
        "cost_cents": shipping.shipping_cents(order.weight_g, zone, service.settings),
        "days": shipping.delivery_days(zone, boxes),
    }


def order_is_empty(order):
    return order.item_count == 0


def order_discounted_items(order):
    return [item for item in order.items if item.discount_bps > 0]
