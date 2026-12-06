from odoo import fields, models


class ResPartner(models.Model):
    _inherit = 'res.partner'

    xc_other_field = fields.Char()


class XcOther(models.Model):
    _name = 'xc.other'
    _description = 'XML completion unrelated model'
