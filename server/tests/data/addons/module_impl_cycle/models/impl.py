from odoo import fields, models


class ImplCycleA(models.Model):
    _name = "impl.cycle.a"
    _inherit = ["impl.cycle.b", "impl.base"]
    _description = "Impl cycle a"


class ImplCycleB(models.Model):
    _name = "impl.cycle.b"
    _inherit = ["impl.cycle.a"]
    _description = "Impl cycle b"
