"""Price labels."""


def total(items: list[int]) -> int:
    return sum(items)


def label(items: list[int]) -> str:
    return "total: " + total(items)
