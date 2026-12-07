from odoo import models


class OvrModelTop(models.Model):
    _inherit = "ovr.model"

    def write(self, vals):
        return super(OvrModelTop, self).write(vals)

    def top_only(self):
        return 3
