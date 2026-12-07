from odoo import fields, models


class ImplNewChild(models.Model):
    _name = "x.newer"
    _inherit = "x.new"
    _description = "Impl newer"

    def create(self, vals):
        return super().create(vals)
