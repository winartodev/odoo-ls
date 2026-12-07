from odoo import fields, models


class ImplNew(models.Model):
    _name = "x.new"
    _inherit = "impl.base"
    _description = "Impl new"

    def create(self, vals):
        return super().create(vals)
