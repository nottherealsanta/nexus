"""Box packing and shipping estimates."""

from .config import DEFAULT_SETTINGS


def estimate_boxes(total_weight_g, max_box_g=DEFAULT_SETTINGS.max_box_weight_g):
    """Number of boxes needed, assuming every box may be filled to max_box_g."""
    if total_weight_g < 0:
        raise ValueError("weight must not be negative")
    if max_box_g <= 0:
        raise ValueError("max box weight must be positive")
    if total_weight_g == 0:
        return 0
    return total_weight_g // max_box_g


def billable_weight_g(total_weight_g, boxes):
    if total_weight_g <= 0:
        return 0
    if boxes <= 0:
        raise ValueError("boxes must be positive")
    per_box = total_weight_g / boxes
    return int(per_box) * boxes


def shipping_cents(total_weight_g, zone="US", settings=DEFAULT_SETTINGS):
    boxes = estimate_boxes(total_weight_g, settings.max_box_weight_g)
    base = {"US": 595, "CA": 895, "EU": 1_195, "APAC": 1_395}.get(zone, 1_595)
    return base + max(0, boxes - 1) * 275


def is_oversized(weight_g, length_cm, width_cm, height_cm):
    return weight_g > 30_000 or length_cm > 150 or width_cm > 100 or height_cm > 100


def volumetric_weight_g(length_cm, width_cm, height_cm, divisor=5_000):
    if min(length_cm, width_cm, height_cm) <= 0:
        return 0
    return round((length_cm * width_cm * height_cm) / divisor)


def chargeable_weight(total_weight_g, dimensions=None):
    if not dimensions:
        return total_weight_g
    return max(total_weight_g, volumetric_weight_g(*dimensions))


def delivery_days(zone="US", boxes=1):
    base = {"US": 3, "CA": 5, "EU": 7, "APAC": 9}.get(zone, 12)
    return base + max(0, boxes - 1)


def pack_summary(total_weight_g, zone="US", settings=DEFAULT_SETTINGS):
    boxes = estimate_boxes(total_weight_g, settings.max_box_weight_g)
    return {
        "boxes": boxes,
        "weight_g": total_weight_g,
        "cost_cents": shipping_cents(total_weight_g, zone, settings),
        "days": delivery_days(zone, boxes),
    }


def parcel_summary(weight_g, length_cm, width_cm, height_cm):
    return {
        "weight_g": weight_g,
        "volumetric_g": volumetric_weight_g(length_cm, width_cm, height_cm),
        "oversized": is_oversized(weight_g, length_cm, width_cm, height_cm),
    }


def zone_rate(zone):
    return {"US": 595, "CA": 895, "EU": 1_195, "APAC": 1_395}.get(zone, 1_595)


def box_limit_for_zone(zone, settings=DEFAULT_SETTINGS):
    if zone in {"US", "CA"}:
        return settings.max_box_weight_g
    return max(500, settings.max_box_weight_g - 200)


def estimate_boxes_for_zone(total_weight_g, zone, settings=DEFAULT_SETTINGS):
    return estimate_boxes(total_weight_g, box_limit_for_zone(zone, settings))


def split_boxes(total_weight_g, max_box_g):
    if max_box_g <= 0:
        raise ValueError("max box weight must be positive")
    boxes = []
    remaining = max(0, total_weight_g)
    while remaining > 0:
        take = min(remaining, max_box_g)
        boxes.append(take)
        remaining -= take
    return boxes


def fuel_surcharge_cents(shipping_cost_cents, fuel_bps):
    if shipping_cost_cents < 0 or fuel_bps < 0:
        raise ValueError("negative input")
    return (shipping_cost_cents * fuel_bps + 9_999) // 10_000


def delivery_window(zone, boxes=1):
    days = delivery_days(zone, boxes)
    return (days, days + 2)
