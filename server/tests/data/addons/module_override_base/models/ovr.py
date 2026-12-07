from odoo import models


class OvrMixin(models.AbstractModel):
    _name = "ovr.mixin"

    def mixin_only(self):
        return 1


class OvrModel(models.Model):
    _name = "ovr.model"
    _inherit = ["ovr.mixin"]

    def write(self, vals):
        return super().write(vals)

    def base_only(self):
        return 2
