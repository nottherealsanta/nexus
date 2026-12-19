"""In-memory inventory reservations and stock movements."""

from dataclasses import dataclass
from .config import DEFAULT_SETTINGS


@dataclass
class StockRecord:
    sku: str
    on_hand: int = 0
    reserved: int = 0
    reorder_point: int = 0

    @property
    def available(self):
        return self.on_hand - self.reserved

    def is_low(self, threshold):
        return self.available <= threshold


class Inventory:
    def __init__(self, settings=DEFAULT_SETTINGS):
        self.settings = settings
        self.records = {}

    def add_stock(self, sku, quantity):
        if quantity <= 0:
            raise ValueError("quantity must be positive")
        record = self.records.setdefault(sku, StockRecord(sku))
        record.on_hand += quantity
        return record.available

    def remove_stock(self, sku, quantity):
        record = self.records.get(sku)
        if record is None or quantity <= 0 or record.on_hand < quantity:
            raise ValueError("insufficient stock")
        record.on_hand -= quantity
        return record.available

    def reserve(self, sku, quantity):
        record = self.records.get(sku)
        if record is None:
            record = StockRecord(sku)
            self.records[sku] = record
        if quantity <= 0 or record.available < quantity:
            raise ValueError("cannot reserve")
        record.reserved += quantity
        return record.available

    def release(self, sku, quantity):
        record = self.records.get(sku)
        if record is None or quantity <= 0 or record.reserved < quantity:
            raise ValueError("cannot release")
        record.reserved -= quantity
        return record.available

    def commit_reservation(self, sku, quantity):
        record = self.records.get(sku)
        if record is None or quantity <= 0 or record.reserved < quantity:
            raise ValueError("cannot commit")
        record.reserved -= quantity
        record.on_hand -= quantity
        return record.available

    def low_stock(self):
        return [
            sku
            for sku, record in sorted(self.records.items())
            if record.is_low(self.settings.low_stock_threshold)
        ]

    def snapshot(self):
        return {
            sku: {
                "on_hand": record.on_hand,
                "reserved": record.reserved,
                "available": record.available,
            }
            for sku, record in sorted(self.records.items())
        }


def allocate_stock(inventory, demands):
    failures = []
    allocated = {}
    for sku, quantity in sorted(demands.items()):
        try:
            inventory.reserve(sku, quantity)
            allocated[sku] = quantity
        except ValueError:
            failures.append(sku)
    return {"allocated": allocated, "failed": failures}


def release_allocation(inventory, allocated):
    for sku, quantity in allocated.items():
        inventory.release(sku, quantity)
    return len(allocated)


def commit_allocation(inventory, allocated):
    for sku, quantity in allocated.items():
        inventory.commit_reservation(sku, quantity)
    return len(allocated)


def restock_plan(inventory, target):
    plan = {}
    for sku, record in sorted(inventory.records.items()):
        needed = max(0, target - record.on_hand)
        if needed:
            plan[sku] = needed
    return plan


def total_on_hand(inventory):
    return sum(record.on_hand for record in inventory.records.values())


def reserved_units(inventory):
    return sum(record.reserved for record in inventory.records.values())


def available_units(inventory):
    return sum(record.available for record in inventory.records.values())
