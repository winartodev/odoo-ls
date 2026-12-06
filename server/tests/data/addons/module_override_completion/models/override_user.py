from odoo import api, models


class OverrideUser(models.Model):
    _inherit = 'override.base'

    def action_confirm(self):
        return super().action_confirm()
