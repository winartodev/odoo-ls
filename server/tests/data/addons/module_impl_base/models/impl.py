from odoo import fields, models


class ImplBase(models.Model):
    _name = "impl.base"
    _description = "Impl base"

    name = fields.Char()

    def create(self, vals):
        return super().create(vals)

    def write(self, vals):
        return super().write(vals)

    def only_in_base(self):
        pass
