from odoo import fields, models


class ImplBaseExtB(models.Model):
    _inherit = "impl.base"

    def create(self, vals):
        return super().create(vals)

    def write(self, vals):
        return super().write(vals)
