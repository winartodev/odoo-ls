from odoo import fields, models


class ResPartner(models.Model):
    _inherit = 'res.partner'

    xc_main_field = fields.Char()


class XcItem(models.Model):
    _inherit = 'xc.item'

    xc_extra = fields.Boolean()
    state = fields.Selection(selection_add=[('cancel', 'Cancelled')])
