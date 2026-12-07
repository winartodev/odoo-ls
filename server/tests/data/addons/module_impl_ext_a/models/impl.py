from odoo import fields, models


class ImplBaseExtA(models.Model):
    _inherit = "impl.base"

    def create(self, vals):
        return super().create(vals)


class ImplDelegating(models.Model):
    _name = "impl.delegating"
    _description = "Impl delegating"
    _inherits = {"impl.base": "base_id"}

    base_id = fields.Many2one("impl.base")

    def create(self, vals):
        return super().create(vals)
