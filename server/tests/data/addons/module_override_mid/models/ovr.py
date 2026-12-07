from odoo import models


class OvrModelMid(models.Model):
    _inherit = "ovr.model"

    def write(self, vals):
        return super().write(vals)

    def mixin_only(self):
        return super().mixin_only()

    def mid_only(self):
        return super().mid_only()
